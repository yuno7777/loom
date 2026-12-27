use dashmap::DashMap;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::CircuitBreakerPolicy;

#[derive(Debug, Clone)]
enum BreakerInner {
    Closed {
        consecutive_failures: u32,
    },
    Open {
        opened_at: Instant,
    },
    HalfOpen {
        probes_in_flight: u32,
        started_at: Instant,
    },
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

/// RAII permit guaranteeing that a `HalfOpen` probe slot is ALWAYS released
/// even if the request is cancelled, times out, returns a non-retriable 4xx, or panics (LOOM-RUST-003).
pub struct ProbePermit {
    registry: Arc<CircuitBreakerRegistry>,
    tier: String,
    is_half_open_probe: bool,
    resolved: bool,
}

impl ProbePermit {
    pub fn record_success(mut self) -> CircuitStateLabel {
        self.resolved = true;
        self.registry.record_success(&self.tier)
    }

    pub fn record_failure(mut self) -> CircuitStateLabel {
        self.resolved = true;
        self.registry.record_failure(&self.tier)
    }

    /// Releases any half-open probe slot without mutating circuit breaker health
    /// (e.g., for client-caused 400/404/422 errors).
    pub fn disarm(mut self) -> CircuitStateLabel {
        self.resolved = true;
        if self.is_half_open_probe {
            self.registry.release_half_open_probe(&self.tier)
        } else {
            self.registry.state_of(&self.tier)
        }
    }
}

impl Drop for ProbePermit {
    fn drop(&mut self) {
        if !self.resolved && self.is_half_open_probe {
            self.registry.release_half_open_probe(&self.tier);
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

    /// Acquires a request execution permit for `tier`.
    /// Transitions `Open -> HalfOpen` once `recovery_timeout_ms` has elapsed and enforces
    /// `half_open_timeout_ms` so stale probes can never permanently wedge a tier.
    pub fn try_acquire(self: &Arc<Self>, tier: &str) -> (Option<ProbePermit>, CircuitStateLabel) {
        let recovery = Duration::from_millis(self.policy.recovery_timeout_ms);
        let half_open_ceiling = Duration::from_millis(self.policy.half_open_timeout_ms.max(1000));
        let mut entry = self
            .tiers
            .entry(tier.to_string())
            .or_insert(BreakerInner::Closed {
                consecutive_failures: 0,
            });

        match entry.value_mut() {
            BreakerInner::Closed { .. } => (
                Some(ProbePermit {
                    registry: Arc::clone(self),
                    tier: tier.to_string(),
                    is_half_open_probe: false,
                    resolved: false,
                }),
                CircuitStateLabel::Closed,
            ),
            BreakerInner::Open { opened_at } => {
                if opened_at.elapsed() >= recovery {
                    *entry.value_mut() = BreakerInner::HalfOpen {
                        probes_in_flight: 1,
                        started_at: Instant::now(),
                    };
                    (
                        Some(ProbePermit {
                            registry: Arc::clone(self),
                            tier: tier.to_string(),
                            is_half_open_probe: true,
                            resolved: false,
                        }),
                        CircuitStateLabel::HalfOpen,
                    )
                } else {
                    (None, CircuitStateLabel::Open)
                }
            }
            BreakerInner::HalfOpen {
                probes_in_flight,
                started_at,
            } => {
                if started_at.elapsed() >= half_open_ceiling {
                    *probes_in_flight = 0;
                    *started_at = Instant::now();
                }
                if *probes_in_flight < self.policy.half_open_max_probes {
                    *probes_in_flight += 1;
                    (
                        Some(ProbePermit {
                            registry: Arc::clone(self),
                            tier: tier.to_string(),
                            is_half_open_probe: true,
                            resolved: false,
                        }),
                        CircuitStateLabel::HalfOpen,
                    )
                } else {
                    (None, CircuitStateLabel::HalfOpen)
                }
            }
        }
    }

    pub fn release_half_open_probe(&self, tier: &str) -> CircuitStateLabel {
        if let Some(mut entry) = self.tiers.get_mut(tier) {
            match entry.value_mut() {
                BreakerInner::HalfOpen {
                    probes_in_flight, ..
                } => {
                    *probes_in_flight = probes_in_flight.saturating_sub(1);
                    CircuitStateLabel::HalfOpen
                }
                BreakerInner::Closed { .. } => CircuitStateLabel::Closed,
                BreakerInner::Open { .. } => CircuitStateLabel::Open,
            }
        } else {
            CircuitStateLabel::Closed
        }
    }

    pub fn state_of(&self, tier: &str) -> CircuitStateLabel {
        let recovery = Duration::from_millis(self.policy.recovery_timeout_ms);
        match self.tiers.get(tier) {
            Some(entry) => match entry.value() {
                BreakerInner::Closed { .. } => CircuitStateLabel::Closed,
                BreakerInner::Open { opened_at } => {
                    if opened_at.elapsed() >= recovery {
                        CircuitStateLabel::HalfOpen
                    } else {
                        CircuitStateLabel::Open
                    }
                }
                BreakerInner::HalfOpen { .. } => CircuitStateLabel::HalfOpen,
            },
            None => CircuitStateLabel::Closed,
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
    fn test_circuit_breaker_lifecycle_and_probe_drop_safety() {
        let policy = CircuitBreakerPolicy {
            failure_threshold: 2,
            recovery_timeout_ms: 40,
            half_open_max_probes: 1,
            half_open_timeout_ms: 30_000,
        };
        let cb = Arc::new(CircuitBreakerRegistry::new(
            policy,
            vec!["local_small".into()],
        ));

        let (p1, st) = cb.try_acquire("local_small");
        assert_eq!(st, CircuitStateLabel::Closed);
        assert_eq!(p1.unwrap().record_failure(), CircuitStateLabel::Closed);

        let (p2, _) = cb.try_acquire("local_small");
        assert_eq!(p2.unwrap().record_failure(), CircuitStateLabel::Open);

        let (p_open, st_open) = cb.try_acquire("local_small");
        assert!(p_open.is_none());
        assert_eq!(st_open, CircuitStateLabel::Open);

        std::thread::sleep(Duration::from_millis(50));

        // First probe transitions to HalfOpen
        let (probe1, st_ho) = cb.try_acquire("local_small");
        assert!(probe1.is_some());
        assert_eq!(st_ho, CircuitStateLabel::HalfOpen);

        // Second concurrent probe rejected while half_open_max_probes == 1
        let (probe2, st_ho2) = cb.try_acquire("local_small");
        assert!(probe2.is_none());
        assert_eq!(st_ho2, CircuitStateLabel::HalfOpen);

        // Simulate cancellation/drop of probe1 WITHOUT record_success/record_failure!
        drop(probe1);

        // Probe slot must be automatically released (zero deadlock!)
        let (probe3, st_ho3) = cb.try_acquire("local_small");
        assert!(probe3.is_some());
        assert_eq!(st_ho3, CircuitStateLabel::HalfOpen);

        // Probe3 succeeds -> Closed
        assert_eq!(probe3.unwrap().record_success(), CircuitStateLabel::Closed);
        let (p_closed, st_closed) = cb.try_acquire("local_small");
        assert!(p_closed.is_some());
        assert_eq!(st_closed, CircuitStateLabel::Closed);
    }
}
