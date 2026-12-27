use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

use crate::auth::{default_cors_origins, AuthConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DegradedSecurityMode {
    #[default]
    PermissiveDev,
    BalancedProd,
    StrictRegulated,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalizationMode {
    #[default]
    Strict,
    TrimOuter,
}

fn default_max_entry_bytes() -> usize {
    2 * 1024 * 1024 // 2 MiB
}

fn default_safety_epoch() -> String {
    "1".to_string()
}

fn default_half_open_timeout_ms() -> u64 {
    30_000
}

fn default_half_open_success_threshold() -> u32 {
    1
}

fn default_window_min_requests() -> u64 {
    20
}

fn default_window_error_rate_threshold() -> f64 {
    0.50
}

fn default_connect_timeout_ms() -> u64 {
    2_000
}

fn default_ttft_timeout_ms() -> u64 {
    30_000
}

fn default_stream_idle_timeout_ms() -> u64 {
    30_000
}

fn default_total_request_timeout_ms() -> u64 {
    120_000
}

fn default_client_write_timeout_ms() -> u64 {
    15_000
}

fn default_pool_idle_timeout_secs() -> u64 {
    90
}

fn default_tcp_keepalive_secs() -> u64 {
    30
}

fn default_retry_budget_ratio() -> f64 {
    0.20
}

fn default_retry_budget_min_per_sec() -> u32 {
    5
}

fn default_max_tier_concurrency() -> usize {
    512
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TimeoutPolicy {
    #[serde(default = "default_connect_timeout_ms")]
    pub connect_timeout_ms: u64,
    #[serde(default = "default_ttft_timeout_ms")]
    pub ttft_timeout_ms: u64,
    #[serde(default = "default_stream_idle_timeout_ms")]
    pub stream_idle_timeout_ms: u64,
    #[serde(default = "default_total_request_timeout_ms")]
    pub total_request_timeout_ms: u64,
    #[serde(default = "default_client_write_timeout_ms")]
    pub client_write_timeout_ms: u64,
    #[serde(default = "default_pool_idle_timeout_secs")]
    pub pool_idle_timeout_secs: u64,
    #[serde(default = "default_tcp_keepalive_secs")]
    pub tcp_keepalive_secs: u64,
}

impl Default for TimeoutPolicy {
    fn default() -> Self {
        Self {
            connect_timeout_ms: default_connect_timeout_ms(),
            ttft_timeout_ms: default_ttft_timeout_ms(),
            stream_idle_timeout_ms: default_stream_idle_timeout_ms(),
            total_request_timeout_ms: default_total_request_timeout_ms(),
            client_write_timeout_ms: default_client_write_timeout_ms(),
            pool_idle_timeout_secs: default_pool_idle_timeout_secs(),
            tcp_keepalive_secs: default_tcp_keepalive_secs(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RetryPolicy {
    #[serde(default = "default_retry_budget_ratio")]
    pub retry_budget_ratio: f64,
    #[serde(default = "default_retry_budget_min_per_sec")]
    pub min_retries_per_sec: u32,
    #[serde(default)]
    pub retry_on_body_read_error: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            retry_budget_ratio: default_retry_budget_ratio(),
            min_retries_per_sec: default_retry_budget_min_per_sec(),
            retry_on_body_read_error: false,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CascadePolicy {
    pub local_confidence_threshold: f64,
    pub brain_timeout_ms: u64,
    pub safe_default_tier: String,
    pub block_on_prompt_injection: bool,
    pub injection_probability_threshold: f64,
    #[serde(default)]
    pub degraded_security_mode: DegradedSecurityMode,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CachePolicy {
    pub enabled: bool,
    pub ttl_seconds: u64,
    pub prefix_window_messages: usize,
    pub bypass_header: String,
    #[serde(default)]
    pub canonicalization: CanonicalizationMode,
    #[serde(default)]
    pub cache_stochastic: bool,
    #[serde(default = "default_max_entry_bytes")]
    pub max_entry_bytes: usize,
    #[serde(default = "default_safety_epoch")]
    pub safety_policy_epoch: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CircuitBreakerPolicy {
    pub failure_threshold: u32,
    pub recovery_timeout_ms: u64,
    pub half_open_max_probes: u32,
    #[serde(default = "default_half_open_timeout_ms")]
    pub half_open_timeout_ms: u64,
    #[serde(default = "default_half_open_success_threshold")]
    pub half_open_success_threshold: u32,
    #[serde(default = "default_window_min_requests")]
    pub window_min_requests: u64,
    #[serde(default = "default_window_error_rate_threshold")]
    pub window_error_rate_threshold: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TierConfig {
    pub upstream_url: String,
    pub model_id: String,
    pub input_cost_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
    #[serde(default)]
    pub failover_chain: Vec<String>,
    #[serde(default = "default_max_tier_concurrency")]
    pub max_concurrency: usize,
    #[serde(default)]
    pub ttft_timeout_ms: Option<u64>,
}

impl TierConfig {
    pub fn compute_cost_usd(&self, prompt_tokens: u64, completion_tokens: u64) -> f64 {
        (prompt_tokens as f64 / 1_000_000.0) * self.input_cost_per_1m_usd
            + (completion_tokens as f64 / 1_000_000.0) * self.output_cost_per_1m_usd
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct RoutingPolicy {
    pub version: String,
    pub cascade: CascadePolicy,
    pub cache: CachePolicy,
    pub circuit_breaker: CircuitBreakerPolicy,
    #[serde(default)]
    pub timeouts: TimeoutPolicy,
    #[serde(default)]
    pub retry: RetryPolicy,
    pub tiers: HashMap<String, TierConfig>,
    pub baseline_tier: String,
}

impl RoutingPolicy {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let raw = std::fs::read_to_string(path)?;
        let expanded = expand_env_vars(&raw);
        let policy: Self = serde_yaml::from_str(&expanded)?;
        Ok(policy)
    }

    pub fn compute_cost_saved_usd(
        &self,
        actual_tier: &str,
        cache_hit: bool,
        prompt_tokens: u64,
        completion_tokens: u64,
    ) -> f64 {
        let baseline = self
            .tiers
            .get(&self.baseline_tier)
            .map(|t| t.compute_cost_usd(prompt_tokens, completion_tokens))
            .unwrap_or(0.0);
        if cache_hit {
            return baseline.max(0.0);
        }
        let actual = self
            .tiers
            .get(actual_tier)
            .map(|t| t.compute_cost_usd(prompt_tokens, completion_tokens))
            .unwrap_or(baseline);
        (baseline - actual).max(0.0)
    }

    pub fn fallback_default(upstream_base: &str) -> Self {
        let url = format!("{upstream_base}/v1/chat/completions");
        let mut tiers = HashMap::new();
        tiers.insert(
            "local_small".to_string(),
            TierConfig {
                upstream_url: url.clone(),
                model_id: "loom-local-small-8b".to_string(),
                input_cost_per_1m_usd: 0.05,
                output_cost_per_1m_usd: 0.10,
                failover_chain: vec!["local_medium".to_string(), "frontier_reasoning".to_string()],
                max_concurrency: default_max_tier_concurrency(),
                ttft_timeout_ms: None,
            },
        );
        tiers.insert(
            "local_medium".to_string(),
            TierConfig {
                upstream_url: url.clone(),
                model_id: "loom-local-medium-32b".to_string(),
                input_cost_per_1m_usd: 0.25,
                output_cost_per_1m_usd: 0.60,
                failover_chain: vec!["frontier_reasoning".to_string(), "local_small".to_string()],
                max_concurrency: default_max_tier_concurrency(),
                ttft_timeout_ms: None,
            },
        );
        tiers.insert(
            "frontier_reasoning".to_string(),
            TierConfig {
                upstream_url: url,
                model_id: "loom-frontier-reasoning".to_string(),
                input_cost_per_1m_usd: 5.00,
                output_cost_per_1m_usd: 15.00,
                failover_chain: vec!["local_medium".to_string()],
                max_concurrency: default_max_tier_concurrency(),
                ttft_timeout_ms: None,
            },
        );
        Self {
            version: "1.0".to_string(),
            cascade: CascadePolicy {
                local_confidence_threshold: 0.85,
                brain_timeout_ms: 5000,
                safe_default_tier: "local_medium".to_string(),
                block_on_prompt_injection: true,
                injection_probability_threshold: 0.80,
                degraded_security_mode: DegradedSecurityMode::PermissiveDev,
            },
            cache: CachePolicy {
                enabled: true,
                ttl_seconds: 3600,
                prefix_window_messages: 4,
                bypass_header: "X-Loom-Cache-Bypass".to_string(),
                canonicalization: CanonicalizationMode::Strict,
                cache_stochastic: false,
                max_entry_bytes: default_max_entry_bytes(),
                safety_policy_epoch: default_safety_epoch(),
            },
            circuit_breaker: CircuitBreakerPolicy {
                failure_threshold: 5,
                recovery_timeout_ms: 15000,
                half_open_max_probes: 2,
                half_open_timeout_ms: default_half_open_timeout_ms(),
                half_open_success_threshold: default_half_open_success_threshold(),
                window_min_requests: default_window_min_requests(),
                window_error_rate_threshold: default_window_error_rate_threshold(),
            },
            timeouts: TimeoutPolicy::default(),
            retry: RetryPolicy::default(),
            tiers,
            baseline_tier: "frontier_reasoning".to_string(),
        }
    }
}

/// Expands `${VAR:-default}` and `${VAR}` patterns using current process environment variables.
/// Uses UTF-8 string slicing so multi-byte characters are preserved losslessly.
pub fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        let rest = &input[cursor..];
        let Some(start_rel) = rest.find("${") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start_rel]);
        let after_open = cursor + start_rel + 2;
        if let Some(end_rel) = input[after_open..].find('}') {
            let expr = &input[after_open..after_open + end_rel];
            let val = if let Some((var, default)) = expr.split_once(":-") {
                std::env::var(var)
                    .ok()
                    .filter(|v| !v.is_empty())
                    .unwrap_or_else(|| default.to_string())
            } else {
                std::env::var(expr).unwrap_or_default()
            };
            out.push_str(&val);
            cursor = after_open + end_rel + 1;
        } else {
            out.push_str(&input[cursor + start_rel..]);
            break;
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct ProxyConfig {
    pub port: u16,
    pub brain_url: String,
    pub redis_url: Option<String>,
    pub policy: RoutingPolicy,
    pub allow_test_hooks: bool,
    pub auth: AuthConfig,
    pub cors_allowed_origins: Vec<String>,
    pub max_body_bytes: usize,
    pub max_concurrent_requests: usize,
    pub shutdown_grace_secs: u64,
}

impl ProxyConfig {
    pub fn from_env() -> Self {
        let port = std::env::var("LOOM_PROXY_PORT")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(8080);
        let brain_url =
            std::env::var("LOOM_BRAIN_URL").unwrap_or_else(|_| "http://127.0.0.1:8000".to_string());
        let redis_url = std::env::var("LOOM_REDIS_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some("redis://127.0.0.1:6379".to_string()));
        let policy_path = std::env::var("LOOM_ROUTING_POLICY_PATH")
            .unwrap_or_else(|_| "configs/routing_policy.yaml".to_string());
        let upstream_url = std::env::var("LOOM_UPSTREAM_URL")
            .unwrap_or_else(|_| "http://127.0.0.1:8081".to_string());
        let allow_test_hooks = std::env::var("LOOM_ALLOW_TEST_HOOKS")
            .ok()
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
            .unwrap_or(false);
        let auth = AuthConfig::from_env();
        let cors_allowed_origins = std::env::var("LOOM_CORS_ALLOWED_ORIGINS")
            .ok()
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_else(default_cors_origins);
        let max_body_bytes = std::env::var("LOOM_MAX_BODY_BYTES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4 * 1024 * 1024); // 4 MiB default
        let max_concurrent_requests = std::env::var("LOOM_MAX_CONCURRENT_REQUESTS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(4096);
        let shutdown_grace_secs = std::env::var("LOOM_SHUTDOWN_GRACE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(30);

        let policy = match RoutingPolicy::from_file(&policy_path) {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(path = %policy_path, error = %e, "Failed to load routing_policy.yaml; using built-in default");
                RoutingPolicy::fallback_default(&upstream_url)
            }
        };

        Self {
            port,
            brain_url,
            redis_url,
            policy,
            allow_test_hooks,
            auth,
            cors_allowed_origins,
            max_body_bytes,
            max_concurrent_requests,
            shutdown_grace_secs,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_expand_env_vars_default() {
        let expanded =
            expand_env_vars("url: ${LOOM_NONEXISTENT_TEST_VAR:-http://127.0.0.1:8081}/v1");
        assert_eq!(expanded, "url: http://127.0.0.1:8081/v1");
    }

    #[test]
    fn test_expand_env_vars_preserves_multibyte_utf8() {
        let raw = "# 日本語コメント 🚀 café — ${LOOM_NONEXISTENT_UTF8:-こんにちは}/αβγ ${UNCLOSED";
        let expanded = expand_env_vars(raw);
        assert_eq!(
            expanded,
            "# 日本語コメント 🚀 café — こんにちは/αβγ ${UNCLOSED"
        );
    }

    #[test]
    fn test_cost_saved_calculation() {
        let policy = RoutingPolicy::fallback_default("http://127.0.0.1:8081");
        let saved_miss = policy.compute_cost_saved_usd("local_small", false, 1000, 1000);
        assert!((saved_miss - 0.01985).abs() < 1e-9);
        let saved_hit = policy.compute_cost_saved_usd("local_small", true, 1000, 1000);
        assert!((saved_hit - 0.020).abs() < 1e-9);
    }
}
