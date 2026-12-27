use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::config::CircuitBreakerPolicy;

const MODE_CLOSED: u64 = 0;
const MODE_OPEN: u64 = 1;
const MODE_HALF_OPEN: u64 = 2;

const MODE_MASK: u64 = 0b11;
const PROBES_SHIFT: u32 = 2;
const PROBES_MASK: u64 = 0x7F; // 7 bits (up to 127 concurrent probes)
const SUCC_SHIFT: u32 = 9;
const SUCC_MASK: u64 = 0x7F; // 7 bits (up to 127 half-open successes)
const TS_SHIFT: u32 = 16; // 48 bits for monotonic ms since process start (~8,900 years)

const WINDOW_BUCKETS: usize = 16;

#[inline]
fn pack_state(mode: u64, probes: u64, half_open_succ: u64, ts_ms: u64) -> u64 {
    (mode & MODE_MASK)
        | ((probes & PROBES_MASK) << PROBES_SHIFT)
        | ((half_open_succ & SUCC_MASK) << SUCC_SHIFT)
        | (ts_ms << TS_SHIFT)
}

#[inline]
fn unpack_state(packed: u64) -> (u64, u64, u64, u64) {
    let mode = packed & MODE_MASK;
    let probes = (packed >> PROBES_SHIFT) & PROBES_MASK;
    let succ = (packed >> SUCC_SHIFT) & SUCC_MASK;
    let ts = packed >> TS_SHIFT;
    (mode, probes, succ, ts)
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

/// Lock-free 16-second ring buffer of 1-second atomic `(total, failures)` buckets.
struct AtomicErrorWindow {
    bucket_sec: [AtomicU64; WINDOW_BUCKETS],
    // Packs (total: u32 in lower 32 bits, failures: u32 in upper 32 bits)
    bucket_counts: [AtomicU64; WINDOW_BUCKETS],
}

impl AtomicErrorWindow {
    fn new() -> Self {
        Self {
            bucket_sec: std::array::from_fn(|_| AtomicU64::new(0)),
            bucket_counts: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    fn record(&self, now_sec: u64, is_failure: bool) {
        let idx = (now_sec as usize) % WINDOW_BUCKETS;
        let prev_sec = self.bucket_sec[idx].load(Ordering::Relaxed);
        if prev_sec != now_sec {
            // Try to claim bucket rotation; if we win, reset counters to 0 before adding.
            if self.bucket_sec[idx]
                .compare_exchange(prev_sec, now_sec, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
            {
                self.bucket_counts[idx].store(0, Ordering::Release);
            }
        }
        let delta: u64 = 1u64 | if is_failure { 1u64 << 32 } else { 0 };
        self.bucket_counts[idx].fetch_add(delta, Ordering::Relaxed);
    }

    fn totals(&self, now_sec: u64) -> (u64, u64) {
        let mut total = 0u64;
        let mut failures = 0u64;
        let cutoff = now_sec.saturating_sub(WINDOW_BUCKETS as u64 - 1);
        for i in 0..WINDOW_BUCKETS {
            let sec = self.bucket_sec[i].load(Ordering::Acquire);
            if sec > 0 && sec >= cutoff && sec <= now_sec {
                let packed = self.bucket_counts[i].load(Ordering::Relaxed);
                total += packed & 0xFFFF_FFFF;
                failures += packed >> 32;
            }
        }
        (total, failures)
    }

    fn reset(&self) {
        for i in 0..WINDOW_BUCKETS {
            self.bucket_sec[i].store(0, Ordering::Relaxed);
            self.bucket_counts[i].store(0, Ordering::Relaxed);
        }
    }
}

/// True lock-free atomic circuit breaker (`AtomicU64` CAS state machine + atomic sliding error window).
/// Zero heap allocations and zero mutex/rwlock acquisitions in steady-state `Closed` mode (LOOM-RUST-005).
pub struct AtomicCircuitBreaker {
    epoch: Instant,
    state: AtomicU64,
    consecutive_failures: AtomicU32,
    window: AtomicErrorWindow,
    failure_threshold: u32,
    recovery_timeout_ms: u64,
    half_open_max_probes: u64,
    half_open_timeout_ms: u64,
    half_open_success_threshold: u64,
    window_min_requests: u64,
    window_error_rate_threshold: f64,
}

impl AtomicCircuitBreaker {
    pub fn new(policy: &CircuitBreakerPolicy) -> Self {
        Self {
            epoch: Instant::now(),
            state: AtomicU64::new(pack_state(MODE_CLOSED, 0, 0, 0)),
            consecutive_failures: AtomicU32::new(0),
            window: AtomicErrorWindow::new(),
            failure_threshold: policy.failure_threshold.max(1),
            recovery_timeout_ms: policy.recovery_timeout_ms.max(1),
            half_open_max_probes: (policy.half_open_max_probes as u64).clamp(1, PROBES_MASK),
            half_open_timeout_ms: policy.half_open_timeout_ms.max(1000),
            half_open_success_threshold: (policy.half_open_success_threshold as u64)
                .clamp(1, SUCC_MASK),
            window_min_requests: policy.window_min_requests.max(1),
            window_error_rate_threshold: policy.window_error_rate_threshold.clamp(0.01, 1.0),
        }
    }

    #[inline]
    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    #[inline]
    fn now_sec(&self) -> u64 {
        self.epoch.elapsed().as_secs() + 1
    }

    pub fn try_acquire(self: &Arc<Self>) -> (Option<ProbePermit>, CircuitStateLabel) {
        // Fast path: single atomic load when Closed (zero CAS, zero lock, zero alloc!)
        let cur = self.state.load(Ordering::Acquire);
        if (cur & MODE_MASK) == MODE_CLOSED {
            return (
                Some(ProbePermit {
                    breaker: Arc::clone(self),
                    is_half_open_probe: false,
                    resolved: false,
                }),
                CircuitStateLabel::Closed,
            );
        }

        let now = self.now_ms();
        let mut observed = cur;
        loop {
            let (mode, probes, succ, ts) = unpack_state(observed);
            match mode {
                MODE_CLOSED => {
                    return (
                        Some(ProbePermit {
                            breaker: Arc::clone(self),
                            is_half_open_probe: false,
                            resolved: false,
                        }),
                        CircuitStateLabel::Closed,
                    );
                }
                MODE_OPEN => {
                    if now.saturating_sub(ts) >= self.recovery_timeout_ms {
                        let next = pack_state(MODE_HALF_OPEN, 1, 0, now);
                        match self.state.compare_exchange_weak(
                            observed,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => {
                                return (
                                    Some(ProbePermit {
                                        breaker: Arc::clone(self),
                                        is_half_open_probe: true,
                                        resolved: false,
                                    }),
                                    CircuitStateLabel::HalfOpen,
                                );
                            }
                            Err(actual) => observed = actual,
                        }
                    } else {
                        return (None, CircuitStateLabel::Open);
                    }
                }
                MODE_HALF_OPEN => {
                    let effective_probes = if now.saturating_sub(ts) >= self.half_open_timeout_ms {
                        0
                    } else {
                        probes
                    };
                    if effective_probes < self.half_open_max_probes {
                        let next_ts = if effective_probes == 0 { now } else { ts };
                        let next = pack_state(MODE_HALF_OPEN, effective_probes + 1, succ, next_ts);
                        match self.state.compare_exchange_weak(
                            observed,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => {
                                return (
                                    Some(ProbePermit {
                                        breaker: Arc::clone(self),
                                        is_half_open_probe: true,
                                        resolved: false,
                                    }),
                                    CircuitStateLabel::HalfOpen,
                                );
                            }
                            Err(actual) => observed = actual,
                        }
                    } else {
                        return (None, CircuitStateLabel::HalfOpen);
                    }
                }
                _ => {
                    // Self-heal impossible bit pattern
                    self.state
                        .store(pack_state(MODE_CLOSED, 0, 0, now), Ordering::Release);
                    observed = self.state.load(Ordering::Acquire);
                }
            }
        }
    }

    pub fn record_success(&self) -> CircuitStateLabel {
        self.window.record(self.now_sec(), false);
        self.consecutive_failures.store(0, Ordering::Relaxed);

        let mut observed = self.state.load(Ordering::Acquire);
        loop {
            let (mode, probes, succ, ts) = unpack_state(observed);
            match mode {
                MODE_CLOSED => return CircuitStateLabel::Closed,
                MODE_HALF_OPEN => {
                    let next_succ = succ + 1;
                    let next_probes = probes.saturating_sub(1);
                    if next_succ >= self.half_open_success_threshold {
                        let next = pack_state(MODE_CLOSED, 0, 0, self.now_ms());
                        match self.state.compare_exchange_weak(
                            observed,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => {
                                self.window.reset();
                                return CircuitStateLabel::Closed;
                            }
                            Err(actual) => observed = actual,
                        }
                    } else {
                        let next = pack_state(MODE_HALF_OPEN, next_probes, next_succ, ts);
                        match self.state.compare_exchange_weak(
                            observed,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => return CircuitStateLabel::HalfOpen,
                            Err(actual) => observed = actual,
                        }
                    }
                }
                MODE_OPEN => {
                    let next = pack_state(MODE_CLOSED, 0, 0, self.now_ms());
                    match self.state.compare_exchange_weak(
                        observed,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => {
                            self.window.reset();
                            return CircuitStateLabel::Closed;
                        }
                        Err(actual) => observed = actual,
                    }
                }
                _ => return CircuitStateLabel::Closed,
            }
        }
    }

    pub fn record_failure(&self) -> CircuitStateLabel {
        let now_sec = self.now_sec();
        let now_ms = self.now_ms();
        self.window.record(now_sec, true);
        let consec = self.consecutive_failures.fetch_add(1, Ordering::Relaxed) + 1;

        let (win_total, win_fail) = self.window.totals(now_sec);
        let rate_tripped = win_total >= self.window_min_requests
            && (win_fail as f64 / win_total as f64) >= self.window_error_rate_threshold;

        let mut observed = self.state.load(Ordering::Acquire);
        loop {
            let (mode, _, _, _) = unpack_state(observed);
            match mode {
                MODE_CLOSED => {
                    if consec >= self.failure_threshold || rate_tripped {
                        let next = pack_state(MODE_OPEN, 0, 0, now_ms);
                        match self.state.compare_exchange_weak(
                            observed,
                            next,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        ) {
                            Ok(_) => return CircuitStateLabel::Open,
                            Err(actual) => observed = actual,
                        }
                    } else {
                        return CircuitStateLabel::Closed;
                    }
                }
                MODE_HALF_OPEN | MODE_OPEN => {
                    let next = pack_state(MODE_OPEN, 0, 0, now_ms);
                    match self.state.compare_exchange_weak(
                        observed,
                        next,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    ) {
                        Ok(_) => return CircuitStateLabel::Open,
                        Err(actual) => observed = actual,
                    }
                }
                _ => return CircuitStateLabel::Open,
            }
        }
    }

    pub fn release_half_open_probe(&self) -> CircuitStateLabel {
        let mut observed = self.state.load(Ordering::Acquire);
        loop {
            let (mode, probes, succ, ts) = unpack_state(observed);
            if mode != MODE_HALF_OPEN {
                return self.state_label();
            }
            let next = pack_state(MODE_HALF_OPEN, probes.saturating_sub(1), succ, ts);
            match self.state.compare_exchange_weak(
                observed,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return CircuitStateLabel::HalfOpen,
                Err(actual) => observed = actual,
            }
        }
    }

    pub fn state_label(&self) -> CircuitStateLabel {
        let (mode, _, _, ts) = unpack_state(self.state.load(Ordering::Acquire));
        match mode {
            MODE_CLOSED => CircuitStateLabel::Closed,
            MODE_OPEN => {
                if self.now_ms().saturating_sub(ts) >= self.recovery_timeout_ms {
                    CircuitStateLabel::HalfOpen
                } else {
                    CircuitStateLabel::Open
                }
            }
            MODE_HALF_OPEN => CircuitStateLabel::HalfOpen,
            _ => CircuitStateLabel::Closed,
        }
    }
}

/// RAII permit guaranteeing that a `HalfOpen` probe slot is ALWAYS released
/// even if the request is cancelled, times out, returns a non-retriable 4xx, or panics (LOOM-RUST-003).
pub struct ProbePermit {
    breaker: Arc<AtomicCircuitBreaker>,
    is_half_open_probe: bool,
    resolved: bool,
}

impl ProbePermit {
    pub fn record_success(mut self) -> CircuitStateLabel {
        self.resolved = true;
        self.breaker.record_success()
    }

    pub fn record_failure(mut self) -> CircuitStateLabel {
        self.resolved = true;
        self.breaker.record_failure()
    }

    pub fn disarm(mut self) -> CircuitStateLabel {
        self.resolved = true;
        if self.is_half_open_probe {
            self.breaker.release_half_open_probe()
        } else {
            self.breaker.state_label()
        }
    }
}

impl Drop for ProbePermit {
    fn drop(&mut self) {
        if !self.resolved && self.is_half_open_probe {
            self.breaker.release_half_open_probe();
        }
    }
}

/// Immutable, zero-lock registry of per-tier lock-free `AtomicCircuitBreaker`s.
pub struct CircuitBreakerRegistry {
    policy: CircuitBreakerPolicy,
    tiers: HashMap<String, Arc<AtomicCircuitBreaker>>,
}

impl CircuitBreakerRegistry {
    pub fn new(policy: CircuitBreakerPolicy, tier_names: impl IntoIterator<Item = String>) -> Self {
        let mut tiers = HashMap::new();
        for name in tier_names {
            tiers.insert(name, Arc::new(AtomicCircuitBreaker::new(&policy)));
        }
        Self { policy, tiers }
    }

    pub fn try_acquire(&self, tier: &str) -> (Option<ProbePermit>, CircuitStateLabel) {
        match self.tiers.get(tier) {
            Some(cb) => cb.try_acquire(),
            None => {
                // Unknown dynamic tier -> temporary permit without breaking steady-state lock-free path
                let fallback = Arc::new(AtomicCircuitBreaker::new(&self.policy));
                fallback.try_acquire()
            }
        }
    }

    pub fn record_failure(&self, tier: &str) -> CircuitStateLabel {
        self.tiers
            .get(tier)
            .map(|cb| cb.record_failure())
            .unwrap_or(CircuitStateLabel::Closed)
    }

    pub fn record_success(&self, tier: &str) -> CircuitStateLabel {
        self.tiers
            .get(tier)
            .map(|cb| cb.record_success())
            .unwrap_or(CircuitStateLabel::Closed)
    }

    pub fn snapshot(&self) -> HashMap<String, CircuitStateLabel> {
        self.tiers
            .iter()
            .map(|(k, cb)| (k.clone(), cb.state_label()))
            .collect()
    }
}

/// Lock-free sliding-window Retry Budget preventing retry amplification storms during
/// simultaneous multi-provider outages (LOOM-REL-004).
pub struct RetryBudget {
    epoch: Instant,
    window_buckets: [AtomicU64; WINDOW_BUCKETS],
    // Packs (requests: u32 in lower 32 bits, retries: u32 in upper 32 bits)
    counts: [AtomicU64; WINDOW_BUCKETS],
    ratio: f64,
    min_retries_per_sec: u64,
}

impl RetryBudget {
    pub fn new(ratio: f64, min_retries_per_sec: u32) -> Self {
        Self {
            epoch: Instant::now(),
            window_buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
            ratio: ratio.clamp(0.0, 1.0),
            min_retries_per_sec: min_retries_per_sec as u64,
        }
    }

    #[inline]
    fn now_sec(&self) -> u64 {
        self.epoch.elapsed().as_secs() + 1
    }

    fn touch_bucket(&self, now_sec: u64) -> usize {
        let idx = (now_sec as usize) % WINDOW_BUCKETS;
        let prev = self.window_buckets[idx].load(Ordering::Relaxed);
        if prev != now_sec
            && self.window_buckets[idx]
                .compare_exchange(prev, now_sec, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        {
            self.counts[idx].store(0, Ordering::Release);
        }
        idx
    }

    pub fn record_request(&self) {
        let now_sec = self.now_sec();
        let idx = self.touch_bucket(now_sec);
        self.counts[idx].fetch_add(1, Ordering::Relaxed);
    }

    /// Returns `true` and consumes a retry slot if within `ratio * requests + min_retries_per_sec * window`.
    pub fn try_consume_retry(&self) -> bool {
        let now_sec = self.now_sec();
        let idx = self.touch_bucket(now_sec);
        let cutoff = now_sec.saturating_sub(WINDOW_BUCKETS as u64 - 1);

        let mut total_reqs = 0u64;
        let mut total_retries = 0u64;
        let mut active_secs = 0u64;
        for i in 0..WINDOW_BUCKETS {
            let sec = self.window_buckets[i].load(Ordering::Acquire);
            if sec > 0 && sec >= cutoff && sec <= now_sec {
                active_secs += 1;
                let packed = self.counts[i].load(Ordering::Relaxed);
                total_reqs += packed & 0xFFFF_FFFF;
                total_retries += packed >> 32;
            }
        }
        let active = active_secs.max(1);
        let allowed = ((total_reqs as f64) * self.ratio).ceil() as u64
            + self.min_retries_per_sec.saturating_mul(active);

        if total_retries < allowed {
            self.counts[idx].fetch_add(1u64 << 32, Ordering::Relaxed);
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn test_circuit_breaker_lifecycle_and_probe_drop_safety() {
        let policy = CircuitBreakerPolicy {
            failure_threshold: 2,
            recovery_timeout_ms: 40,
            half_open_max_probes: 1,
            half_open_timeout_ms: 30_000,
            half_open_success_threshold: 1,
            window_min_requests: 50,
            window_error_rate_threshold: 0.50,
        };
        let cb = CircuitBreakerRegistry::new(policy, vec!["local_small".into()]);

        let (p1, st) = cb.try_acquire("local_small");
        assert_eq!(st, CircuitStateLabel::Closed);
        assert_eq!(p1.unwrap().record_failure(), CircuitStateLabel::Closed);

        let (p2, _) = cb.try_acquire("local_small");
        assert_eq!(p2.unwrap().record_failure(), CircuitStateLabel::Open);

        let (p_open, st_open) = cb.try_acquire("local_small");
        assert!(p_open.is_none());
        assert_eq!(st_open, CircuitStateLabel::Open);

        std::thread::sleep(Duration::from_millis(50));

        let (probe1, st_ho) = cb.try_acquire("local_small");
        assert!(probe1.is_some());
        assert_eq!(st_ho, CircuitStateLabel::HalfOpen);

        let (probe2, st_ho2) = cb.try_acquire("local_small");
        assert!(probe2.is_none());
        assert_eq!(st_ho2, CircuitStateLabel::HalfOpen);

        // Dropping probe1 releases HalfOpen slot automatically (zero deadlock)
        drop(probe1);

        let (probe3, st_ho3) = cb.try_acquire("local_small");
        assert!(probe3.is_some());
        assert_eq!(st_ho3, CircuitStateLabel::HalfOpen);

        assert_eq!(probe3.unwrap().record_success(), CircuitStateLabel::Closed);
    }

    #[test]
    fn test_sliding_window_interleaved_error_rate_trips_breaker() {
        let policy = CircuitBreakerPolicy {
            failure_threshold: 100, // high consecutive threshold
            recovery_timeout_ms: 1000,
            half_open_max_probes: 1,
            half_open_timeout_ms: 30_000,
            half_open_success_threshold: 1,
            window_min_requests: 10,
            window_error_rate_threshold: 0.50,
        };
        let cb = CircuitBreakerRegistry::new(policy, vec!["tier_a".into()]);
        // Alternate success/failure (consecutive failures never exceeds 1, yet error rate = 50%!)
        let mut tripped = false;
        for _ in 0..6 {
            let (ps, _) = cb.try_acquire("tier_a");
            if let Some(p) = ps {
                p.record_success();
            }
            let (pf, _) = cb.try_acquire("tier_a");
            if let Some(p) = pf {
                if p.record_failure() == CircuitStateLabel::Open {
                    tripped = true;
                    break;
                }
            }
        }
        assert!(
            tripped,
            "sustained 50% interleaved errors must trip sliding-window breaker"
        );
    }

    #[test]
    fn test_lock_free_multithreaded_contention_stress() {
        let policy = CircuitBreakerPolicy {
            failure_threshold: 3,
            recovery_timeout_ms: 5,
            half_open_max_probes: 2,
            half_open_timeout_ms: 1000,
            half_open_success_threshold: 2,
            window_min_requests: 100,
            window_error_rate_threshold: 0.80,
        };
        let cb = Arc::new(CircuitBreakerRegistry::new(policy, vec!["hot".into()]));
        let mut handles = Vec::new();
        for t in 0..16 {
            let cb_c = Arc::clone(&cb);
            handles.push(std::thread::spawn(move || {
                for i in 0..5_000 {
                    let (permit, _) = cb_c.try_acquire("hot");
                    if let Some(p) = permit {
                        match (t + i) % 5 {
                            0 => {
                                p.record_failure();
                            }
                            1 => {
                                // Simulate cancellation/drop without resolution
                                drop(p);
                            }
                            _ => {
                                p.record_success();
                            }
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        // After contention completes, ensure breaker can settle cleanly to Closed
        std::thread::sleep(Duration::from_millis(10));
        for _ in 0..4 {
            let (p, _) = cb.try_acquire("hot");
            if let Some(permit) = p {
                permit.record_success();
            }
        }
        assert_eq!(cb.snapshot()["hot"], CircuitStateLabel::Closed);
    }

    #[test]
    fn test_retry_budget_caps_retry_storm() {
        let budget = RetryBudget::new(0.20, 2);
        for _ in 0..10 {
            budget.record_request();
        }
        // Allowed = ceil(10 * 0.20) + 2*1 = 4 retries
        let mut granted = 0;
        for _ in 0..20 {
            if budget.try_consume_retry() {
                granted += 1;
            }
        }
        assert_eq!(granted, 4);
    }
}
