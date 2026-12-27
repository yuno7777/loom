use axum::http::StatusCode;
use rand::{rngs::StdRng, Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::RwLock;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct TierChaosProfile {
    pub ttft_ms: u64,
    pub itl_ms: u64,
    pub tokens_per_response: usize,
    pub error_429_rate: f64,
    pub error_502_rate: f64,
    #[serde(default)]
    pub error_529_rate: f64,
    #[serde(default)]
    pub pre_first_token_abort_rate: f64,
    #[serde(default)]
    pub mid_stream_abort_rate: f64,
    #[serde(default)]
    pub malformed_sse_rate: f64,
    #[serde(default)]
    pub error_in_200_sse_rate: f64,
    #[serde(default)]
    pub stall_rate: f64,
    #[serde(default)]
    pub stall_ms: u64,
    /// When > 0.0, applies deterministic Box-Muller log-normal jitter to TTFT and ITL.
    #[serde(default)]
    pub lognormal_sigma: f64,
    /// Probability of emitting realistic OpenAI `tool_calls` SSE deltas when tools are provided (or forced).
    #[serde(default)]
    pub tool_calls_rate: f64,
}

impl Default for TierChaosProfile {
    fn default() -> Self {
        Self {
            ttft_ms: 0,
            itl_ms: 0,
            tokens_per_response: 8,
            error_429_rate: 0.0,
            error_502_rate: 0.0,
            error_529_rate: 0.0,
            pre_first_token_abort_rate: 0.0,
            mid_stream_abort_rate: 0.0,
            malformed_sse_rate: 0.0,
            error_in_200_sse_rate: 0.0,
            stall_rate: 0.0,
            stall_ms: 0,
            lognormal_sigma: 0.0,
            tool_calls_rate: 0.0,
        }
    }
}

/// Deterministic Chaos v2 per-request streaming/latency fault decision (LOOM-REL-005).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamFault {
    None,
    PreFirstTokenAbort,
    MidStreamAbortAfter { tokens: usize },
    MalformedSse,
    ErrorIn200Sse { after_tokens: usize },
}

#[derive(Debug, Clone)]
pub struct RequestChaosPlan {
    pub ttft_ms: u64,
    pub itl_ms: u64,
    pub stream_fault: StreamFault,
    pub emit_tool_calls: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChaosConfig {
    pub version: String,
    pub seed: u64,
    pub profiles: HashMap<String, HashMap<String, TierChaosProfile>>,
    pub active_profile: String,
}

impl ChaosConfig {
    pub fn from_file(path: impl AsRef<Path>) -> Result<Self, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let cfg: Self = serde_yaml_ng::from_str(&content)?;
        Ok(cfg)
    }

    pub fn fallback_default() -> Self {
        let mut normal = HashMap::new();
        normal.insert(
            "local_small".to_string(),
            TierChaosProfile {
                ttft_ms: 8,
                itl_ms: 2,
                tokens_per_response: 16,
                ..TierChaosProfile::default()
            },
        );
        normal.insert(
            "local_medium".to_string(),
            TierChaosProfile {
                ttft_ms: 20,
                itl_ms: 5,
                tokens_per_response: 24,
                ..TierChaosProfile::default()
            },
        );
        normal.insert(
            "frontier_reasoning".to_string(),
            TierChaosProfile {
                ttft_ms: 60,
                itl_ms: 12,
                tokens_per_response: 32,
                ..TierChaosProfile::default()
            },
        );
        let mut profiles = HashMap::new();
        profiles.insert("normal".to_string(), normal);
        Self {
            version: "2.0".to_string(),
            seed: 42,
            profiles,
            active_profile: "normal".to_string(),
        }
    }
}

pub struct ChaosState {
    pub seed: u64,
    pub profiles: HashMap<String, HashMap<String, TierChaosProfile>>,
    active_profile: RwLock<String>,
    counter: AtomicU64,
}

impl ChaosState {
    pub fn new(config: ChaosConfig) -> Self {
        Self {
            seed: config.seed,
            profiles: config.profiles,
            active_profile: RwLock::new(config.active_profile),
            counter: AtomicU64::new(0),
        }
    }

    pub fn active_profile_name(&self) -> String {
        self.active_profile
            .read()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "normal".to_string())
    }

    pub fn set_active_profile(&self, name: &str) -> Result<(), String> {
        if !self.profiles.contains_key(name) {
            return Err(format!("unknown chaos profile: {name}"));
        }
        if let Ok(mut guard) = self.active_profile.write() {
            *guard = name.to_string();
        }
        Ok(())
    }

    pub fn profile_for_tier(&self, tier: &str) -> TierChaosProfile {
        let active = self.active_profile_name();
        self.profiles
            .get(&active)
            .and_then(|tiers| tiers.get(tier))
            .cloned()
            .unwrap_or_default()
    }

    pub fn infer_tier(header_tier: Option<&str>, model: &str) -> &'static str {
        if let Some(t) = header_tier {
            match t.trim() {
                "local_small" => return "local_small",
                "local_medium" => return "local_medium",
                "frontier_reasoning" => return "frontier_reasoning",
                _ => {}
            }
        }
        let lower = model.to_ascii_lowercase();
        if lower.contains("frontier") || lower.contains("reasoning") {
            "frontier_reasoning"
        } else if lower.contains("medium") || lower.contains("32b") {
            "local_medium"
        } else {
            "local_small"
        }
    }

    fn seeded_rng(&self, salt: u64) -> StdRng {
        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        StdRng::seed_from_u64(
            self.seed
                .wrapping_add(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15))
                .wrapping_add(salt),
        )
    }

    /// Determines whether to inject an HTTP 429, 502, or 529 error.
    /// When `force_status` is provided, it applies to `force_tier` (defaulting to `local_small`).
    pub fn maybe_inject_error(
        &self,
        tier: &str,
        profile: &TierChaosProfile,
        force_status: Option<u16>,
        force_tier: Option<&str>,
    ) -> Option<StatusCode> {
        if let Some(code) = force_status {
            let target_tier = force_tier.unwrap_or("local_small");
            if tier == target_tier {
                return match code {
                    429 => Some(StatusCode::TOO_MANY_REQUESTS),
                    502 => Some(StatusCode::BAD_GATEWAY),
                    503 => Some(StatusCode::SERVICE_UNAVAILABLE),
                    500 => Some(StatusCode::INTERNAL_SERVER_ERROR),
                    _ => StatusCode::from_u16(code).ok(),
                };
            }
            return None;
        }

        if profile.error_429_rate <= 0.0
            && profile.error_502_rate <= 0.0
            && profile.error_529_rate <= 0.0
        {
            return None;
        }

        let mut rng = self.seeded_rng(0x1111);
        let roll: f64 = rng.gen();
        if roll < profile.error_429_rate {
            Some(StatusCode::TOO_MANY_REQUESTS)
        } else if roll < profile.error_429_rate + profile.error_502_rate {
            Some(StatusCode::BAD_GATEWAY)
        } else if roll < profile.error_429_rate + profile.error_502_rate + profile.error_529_rate {
            StatusCode::from_u16(529).ok()
        } else {
            None
        }
    }

    /// Generates a deterministic Chaos v2 execution plan for a request (log-normal timing,
    /// stalls, streaming faults, and tool-call SSE deltas) (LOOM-REL-005).
    pub fn plan_request(
        &self,
        profile: &TierChaosProfile,
        has_tools: bool,
        force_fault: Option<&str>,
    ) -> RequestChaosPlan {
        let mut rng = self.seeded_rng(0x5555);

        let mut ttft_ms = if profile.lognormal_sigma > 0.0 && profile.ttft_ms > 0 {
            sample_lognormal_ms(&mut rng, profile.ttft_ms, profile.lognormal_sigma)
        } else {
            profile.ttft_ms
        };
        let itl_ms = if profile.lognormal_sigma > 0.0 && profile.itl_ms > 0 {
            sample_lognormal_ms(&mut rng, profile.itl_ms, profile.lognormal_sigma)
        } else {
            profile.itl_ms
        };

        if profile.stall_ms > 0 && profile.stall_rate > 0.0 && rng.gen::<f64>() < profile.stall_rate
        {
            ttft_ms = ttft_ms.saturating_add(profile.stall_ms);
        }

        let stream_fault = if let Some(forced) = force_fault {
            match forced.trim().to_ascii_lowercase().as_str() {
                "pre_first_token_abort" => StreamFault::PreFirstTokenAbort,
                "mid_stream_abort" => StreamFault::MidStreamAbortAfter { tokens: 2 },
                "malformed_sse" => StreamFault::MalformedSse,
                "error_in_200_early" => StreamFault::ErrorIn200Sse { after_tokens: 0 },
                "error_in_200_mid" => StreamFault::ErrorIn200Sse { after_tokens: 2 },
                _ => StreamFault::None,
            }
        } else {
            let roll: f64 = rng.gen();
            let p1 = profile.pre_first_token_abort_rate;
            let p2 = p1 + profile.mid_stream_abort_rate;
            let p3 = p2 + profile.malformed_sse_rate;
            let p4 = p3 + profile.error_in_200_sse_rate;
            if roll < p1 {
                StreamFault::PreFirstTokenAbort
            } else if roll < p2 {
                let k = (profile.tokens_per_response / 2).clamp(1, 4);
                StreamFault::MidStreamAbortAfter { tokens: k }
            } else if roll < p3 {
                StreamFault::MalformedSse
            } else if roll < p4 {
                let after = if rng.gen::<bool>() { 0 } else { 2 };
                StreamFault::ErrorIn200Sse {
                    after_tokens: after,
                }
            } else {
                StreamFault::None
            }
        };

        let emit_tool_calls = has_tools
            && (profile.tool_calls_rate >= 1.0 || rng.gen::<f64>() < profile.tool_calls_rate);

        RequestChaosPlan {
            ttft_ms,
            itl_ms,
            stream_fault,
            emit_tool_calls,
        }
    }
}

fn sample_lognormal_ms(rng: &mut StdRng, median_ms: u64, sigma: f64) -> u64 {
    let u1: f64 = rng.gen::<f64>().max(1e-9);
    let u2: f64 = rng.gen::<f64>();
    let z = (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos();
    let mult = (sigma.clamp(0.0, 1.5) * z).exp();
    ((median_ms as f64) * mult)
        .round()
        .clamp(0.0, (median_ms * 10) as f64) as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_force_status_only_triggers_primary_tier() {
        let state = ChaosState::new(ChaosConfig::fallback_default());
        let profile = state.profile_for_tier("local_small");
        assert_eq!(
            state.maybe_inject_error("local_small", &profile, Some(429), None),
            Some(StatusCode::TOO_MANY_REQUESTS)
        );
        assert_eq!(
            state.maybe_inject_error("local_medium", &profile, Some(429), None),
            None
        );
    }

    #[test]
    fn test_deterministic_error_rates() {
        let state = ChaosState::new(ChaosConfig::fallback_default());
        let profile = TierChaosProfile {
            ttft_ms: 0,
            itl_ms: 0,
            tokens_per_response: 4,
            error_429_rate: 0.35,
            error_502_rate: 0.15,
            ..TierChaosProfile::default()
        };
        let mut c429 = 0usize;
        let mut c502 = 0usize;
        let n = 10_000usize;
        for _ in 0..n {
            match state.maybe_inject_error("local_small", &profile, None, None) {
                Some(StatusCode::TOO_MANY_REQUESTS) => c429 += 1,
                Some(StatusCode::BAD_GATEWAY) => c502 += 1,
                _ => {}
            }
        }
        let r429 = c429 as f64 / n as f64;
        let r502 = c502 as f64 / n as f64;
        assert!((r429 - 0.35).abs() < 0.03, "429 rate was {r429}");
        assert!((r502 - 0.15).abs() < 0.03, "502 rate was {r502}");
    }

    #[test]
    fn test_chaos_v2_seeded_stream_faults_and_lognormal() {
        let s1 = ChaosState::new(ChaosConfig::fallback_default());
        let s2 = ChaosState::new(ChaosConfig::fallback_default());
        let p = TierChaosProfile {
            ttft_ms: 15,
            itl_ms: 3,
            tokens_per_response: 8,
            pre_first_token_abort_rate: 0.15,
            mid_stream_abort_rate: 0.25,
            malformed_sse_rate: 0.20,
            error_in_200_sse_rate: 0.20,
            lognormal_sigma: 0.35,
            tool_calls_rate: 1.0,
            ..TierChaosProfile::default()
        };
        let mut saw_mid = false;
        let mut saw_malformed = false;
        let mut saw_err200 = false;
        for _ in 0..200 {
            let plan1 = s1.plan_request(&p, true, None);
            let plan2 = s2.plan_request(&p, true, None);
            assert_eq!(plan1.stream_fault, plan2.stream_fault);
            assert_eq!(plan1.ttft_ms, plan2.ttft_ms);
            assert!(plan1.emit_tool_calls);
            match plan1.stream_fault {
                StreamFault::MidStreamAbortAfter { .. } => saw_mid = true,
                StreamFault::MalformedSse => saw_malformed = true,
                StreamFault::ErrorIn200Sse { .. } => saw_err200 = true,
                _ => {}
            }
        }
        assert!(saw_mid && saw_malformed && saw_err200);
    }
}
