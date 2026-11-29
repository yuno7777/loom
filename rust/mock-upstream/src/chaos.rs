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
}

impl Default for TierChaosProfile {
    fn default() -> Self {
        Self {
            ttft_ms: 0,
            itl_ms: 0,
            tokens_per_response: 8,
            error_429_rate: 0.0,
            error_502_rate: 0.0,
        }
    }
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
        let cfg: Self = serde_yaml::from_str(&content)?;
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
                error_429_rate: 0.0,
                error_502_rate: 0.0,
            },
        );
        normal.insert(
            "local_medium".to_string(),
            TierChaosProfile {
                ttft_ms: 20,
                itl_ms: 5,
                tokens_per_response: 24,
                error_429_rate: 0.0,
                error_502_rate: 0.0,
            },
        );
        normal.insert(
            "frontier_reasoning".to_string(),
            TierChaosProfile {
                ttft_ms: 60,
                itl_ms: 12,
                tokens_per_response: 32,
                error_429_rate: 0.0,
                error_502_rate: 0.0,
            },
        );
        let mut profiles = HashMap::new();
        profiles.insert("normal".to_string(), normal);
        Self {
            version: "1.0".to_string(),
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

    /// Determines whether to inject an HTTP 429 or 502 error.
    /// When `force_status` is provided, it applies to `force_tier` (defaulting to `local_small`)
    /// so deterministic failover tests observe failure on primary tier and success on fallback.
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

        if profile.error_429_rate <= 0.0 && profile.error_502_rate <= 0.0 {
            return None;
        }

        let seq = self.counter.fetch_add(1, Ordering::Relaxed);
        let mut rng = StdRng::seed_from_u64(
            self.seed
                .wrapping_add(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
        );
        let roll: f64 = rng.gen();
        if roll < profile.error_429_rate {
            Some(StatusCode::TOO_MANY_REQUESTS)
        } else if roll < profile.error_429_rate + profile.error_502_rate {
            Some(StatusCode::BAD_GATEWAY)
        } else {
            None
        }
    }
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
}
