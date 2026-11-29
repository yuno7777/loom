use dashmap::DashMap;
use serde::Serialize;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::config::CircuitBreakerPolicy;

#[derive(Debug, Clone)]
enum BreakerInner {
    Closed { consecutive_failures: u32 },
    Open { opened_at: Instant },
    HalfOpen { probes_in_flight: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CircuitStateLabel {
    Closed,
    Open,
    HalfOpen,
}

impl CircuitStateLabel {
    pub fn as_metric_value(self) -> f64 {
        match self {
            Self::Closed => 0.0,
            Self::Open => 1.0,
            Self::HalfOpen => 2.0,
        }
    }
}

pub struct CircuitBreakerRegistry {
    policy: CircuitBreakerPolicy,
    tiers: DashMap<String, BreakerInner>,
}

impl CircuitBreakerRegistry {
    pub fn new(policy: CircuitBreakerPolicy, tier_names: impl IntoIterator<Item = String>) -> Self {
        let tiers = DashMap::new();
        for name in tier_names {
            tiers.insert(
                name,
                BreakerInner::Closed {
                    consecutive_failures: 0,
                },
            );
        }
        Self { policy, tiers }
    }

    /// Checks whether a request is allowed to execute against `tier`.
    /// Transitions `Open -> HalfOpen` once `recovery_timeout_ms` has elapsed.
    pub fn allow_request(&self, tier: &str) -> (bool, CircuitStateLabel) {
        let recovery = Duration::from_millis(self.policy.recovery_timeout_ms);
        let mut entry = self
            .tiers
            .entry(tier.to_string())
            .or_insert(BreakerInner::Closed {
                consecutive_failures: 0,
            });

        match entry.value_mut() {
            BreakerInner::Closed { .. } => (true, CircuitStateLabel::Closed),
            BreakerInner::Open { opened_at } => {
                if opened_at.elapsed() >= recovery {
                    *entry.value_mut() = BreakerInner::HalfOpen {
                        probes_in_flight: 1,
                    };
                    (true, CircuitStateLabel::HalfOpen)
                } else {
                    (false, CircuitStateLabel::Open)
                }
            }
            BreakerInner::HalfOpen { probes_in_flight } => {
                if *probes_in_flight < self.policy.half_open_max_probes {
                    *probes_in_flight += 1;
                    (true, CircuitStateLabel::HalfOpen)
                } else {
                    (false, CircuitStateLabel::HalfOpen)
                }
            }
        }
    }

    pub fn record_success(&self, tier: &str) -> CircuitStateLabel {
        self.tiers.insert(
            tier.to_string(),
            BreakerInner::Closed {
                consecutive_failures: 0,
            },
        );
        CircuitStateLabel::Closed
    }

    pub fn record_failure(&self, tier: &str) -> CircuitStateLabel {
        let mut entry = self
            .tiers
            .entry(tier.to_string())
            .or_insert(BreakerInner::Closed {
                consecutive_failures: 0,
            });
        match entry.value_mut() {
            BreakerInner::Closed {
                consecutive_failures,
            } => {
                *consecutive_failures += 1;
                if *consecutive_failures >= self.policy.failure_threshold {
                    *entry.value_mut() = BreakerInner::Open {
                        opened_at: Instant::now(),
                    };
                    CircuitStateLabel::Open
                } else {
                    CircuitStateLabel::Closed
                }
            }
            BreakerInner::HalfOpen { .. } | BreakerInner::Open { .. } => {
                *entry.value_mut() = BreakerInner::Open {
                    opened_at: Instant::now(),
                };
                CircuitStateLabel::Open
            }
        }
    }

    pub fn snapshot(&self) -> HashMap<String, CircuitStateLabel> {
        let recovery = Duration::from_millis(self.policy.recovery_timeout_ms);
        self.tiers
            .iter()
            .map(|e| {
                let label = match e.value() {
                    BreakerInner::Closed { .. } => CircuitStateLabel::Closed,
                    BreakerInner::Open { opened_at } => {
                        if opened_at.elapsed() >= recovery {
                            CircuitStateLabel::HalfOpen
                        } else {
                            CircuitStateLabel::Open
                        }
                    }
                    BreakerInner::HalfOpen { .. } => CircuitStateLabel::HalfOpen,
                };
                (e.key().clone(), label)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_circuit_breaker_lifecycle() {
        let policy = CircuitBreakerPolicy {
            failure_threshold: 2,
            recovery_timeout_ms: 40,
            half_open_max_probes: 1,
        };
        let cb = CircuitBreakerRegistry::new(policy, vec!["local_small".into()]);

        assert_eq!(
            cb.allow_request("local_small"),
            (true, CircuitStateLabel::Closed)
        );
        assert_eq!(cb.record_failure("local_small"), CircuitStateLabel::Closed);
        assert_eq!(cb.record_failure("local_small"), CircuitStateLabel::Open);
        assert_eq!(
            cb.allow_request("local_small"),
            (false, CircuitStateLabel::Open)
        );

        std::thread::sleep(Duration::from_millis(50));
        // First probe transitions to HalfOpen
        assert_eq!(
            cb.allow_request("local_small"),
            (true, CircuitStateLabel::HalfOpen)
        );
        // Second concurrent probe rejected while half_open_max_probes == 1
        assert_eq!(
            cb.allow_request("local_small"),
            (false, CircuitStateLabel::HalfOpen)
        );

        // Probe succeeds -> Closed
        assert_eq!(cb.record_success("local_small"), CircuitStateLabel::Closed);
        assert_eq!(
            cb.allow_request("local_small"),
            (true, CircuitStateLabel::Closed)
        );
    }
}
