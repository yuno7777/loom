use reqwest::header::HeaderMap as ReqHeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::config::{ProviderConfig, ProviderKind, RoutingPolicy, TierConfig};
use crate::security::validate_upstream_url;
use crate::types::ChatCompletionRequest;

/// Wrapper ensuring provider API keys can NEVER leak into Debug logs or serialized JSON (LOOM-PROVIDER-001).
#[derive(Clone)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(val: String) -> Self {
        Self(val)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretString {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("[REDACTED]")
    }
}

/// Hard capability requirements extracted from an incoming request (LOOM-PROVIDER-004).
#[derive(Debug, Clone, Default)]
pub struct RequiredCapabilities {
    pub needs_vision: bool,
    pub needs_audio: bool,
    pub needs_tools: bool,
    pub needs_json_schema: bool,
    pub min_context_tokens: usize,
    pub min_quality_floor: Option<String>,
    pub preferred_region: Option<String>,
}

impl RequiredCapabilities {
    pub fn from_request(
        req: &ChatCompletionRequest,
        min_tier_hdr: Option<&str>,
        region_hdr: Option<&str>,
    ) -> Self {
        let mut needs_vision = false;
        let mut needs_audio = false;
        for msg in &req.messages {
            if let Value::Array(parts) = &msg.content {
                for p in parts {
                    if let Some(t) = p.get("type").and_then(|v| v.as_str()) {
                        if matches!(t, "image_url" | "image" | "input_image") {
                            needs_vision = true;
                        }
                        if matches!(t, "input_audio" | "audio") {
                            needs_audio = true;
                        }
                    }
                    if p.get("image_url").is_some() {
                        needs_vision = true;
                    }
                    if p.get("input_audio").is_some() {
                        needs_audio = true;
                    }
                }
            } else if let Value::String(s) = &msg.content {
                if s.contains("data:image/") {
                    needs_vision = true;
                }
                if s.contains("data:audio/") {
                    needs_audio = true;
                }
            }
        }
        let needs_tools = req
            .extra
            .get("tools")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty())
            || req.messages.iter().any(|m| m.tool_calls.is_some());
        let needs_json_schema = req
            .extra
            .get("response_format")
            .and_then(|v| v.get("type"))
            .and_then(|v| v.as_str())
            .is_some_and(|t| matches!(t, "json_schema" | "json_object"));
        let min_context_tokens = (req.estimate_prompt_tokens() as usize)
            .saturating_add(req.max_completion_tokens.or(req.max_tokens).unwrap_or(256));

        Self {
            needs_vision,
            needs_audio,
            needs_tools,
            needs_json_schema,
            min_context_tokens,
            min_quality_floor: min_tier_hdr
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            preferred_region: region_hdr
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
        }
    }

    pub fn tier_satisfies(&self, tier_name: &str, cfg: &TierConfig) -> bool {
        if self.needs_vision && !cfg.supports_vision {
            return false;
        }
        if self.needs_audio && !cfg.supports_audio {
            return false;
        }
        if self.needs_tools && !cfg.supports_tools {
            return false;
        }
        if self.needs_json_schema && !cfg.supports_json_schema {
            return false;
        }
        if cfg.context_window > 0 && self.min_context_tokens > cfg.context_window {
            return false;
        }
        if let Some(ref floor) = self.min_quality_floor {
            if tier_rank(tier_name) < tier_rank(floor) {
                return false;
            }
        }
        true
    }
}

pub fn tier_rank(tier: &str) -> u8 {
    match tier {
        "local_small" => 1,
        "local_medium" => 2,
        "frontier_reasoning" => 3,
        _ => 2,
    }
}

/// Canonical provider error classification (LOOM-PROVIDER-003).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CanonicalProviderError {
    RateLimited { retry_after_secs: u64 },
    Overloaded,
    ContextLengthExceeded,
    AuthError,
    InvalidRequest,
    ServerError,
}

impl CanonicalProviderError {
    pub fn classify(status_u16: u16, headers: &ReqHeaderMap, body: &str) -> Self {
        let retry_after = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .unwrap_or(5);

        match status_u16 {
            429 => Self::RateLimited {
                retry_after_secs: retry_after,
            },
            529 => Self::Overloaded,
            401 | 403 => Self::AuthError,
            400 | 422 => {
                let lower = body.to_ascii_lowercase();
                if lower.contains("context_length_exceeded")
                    || lower.contains("maximum context length")
                    || lower.contains("prompt is too long")
                    || lower.contains("token limit")
                {
                    Self::ContextLengthExceeded
                } else {
                    Self::InvalidRequest
                }
            }
            500..=599 => Self::ServerError,
            _ => Self::InvalidRequest,
        }
    }

    pub fn should_failover(&self) -> bool {
        matches!(
            self,
            Self::RateLimited { .. }
                | Self::Overloaded
                | Self::ServerError
                | Self::ContextLengthExceeded
        )
    }
}

/// Runtime endpoint stats for Power-of-Two-Choices (P2C) EWMA load balancing & rate-limit tracking
/// (LOOM-PROVIDER-003, LOOM-PROVIDER-006).
pub struct EndpointRuntime {
    pub url: String,
    pub provider_name: String,
    pub region: Option<String>,
    pub weight: f64,
    epoch: Instant,
    /// EWMA TTFT stored in microseconds (atomic lock-free).
    ewma_ttft_us: AtomicU64,
    inflight: AtomicUsize,
    cooldown_until_ms: AtomicU64,
    remaining_rpm: AtomicU64,
    /// GPU KV-cache utilization in basis points (0..=10_000, where 9500 = 95.00%) (LOOM-PROVIDER-008).
    gpu_kv_cache_usage_bps: AtomicU64,
    /// Waiting request queue depth scraped from vLLM / SGLang `/metrics` (LOOM-PROVIDER-008).
    gpu_waiting_requests: AtomicU64,
    /// Dynamically discovered models from `/v1/models` or Ollama `/api/tags`.
    discovered_models: std::sync::RwLock<Vec<String>>,
}

impl EndpointRuntime {
    pub fn new(url: String, provider_name: String, region: Option<String>, weight: f64) -> Self {
        Self {
            url,
            provider_name,
            region,
            weight: weight.max(0.1),
            epoch: Instant::now(),
            ewma_ttft_us: AtomicU64::new(50_000), // 50 ms initial prior
            inflight: AtomicUsize::new(0),
            cooldown_until_ms: AtomicU64::new(0),
            remaining_rpm: AtomicU64::new(u64::MAX),
            gpu_kv_cache_usage_bps: AtomicU64::new(0),
            gpu_waiting_requests: AtomicU64::new(0),
            discovered_models: std::sync::RwLock::new(Vec::new()),
        }
    }

    fn now_ms(&self) -> u64 {
        self.epoch.elapsed().as_millis() as u64
    }

    pub fn is_cooled_down(&self) -> bool {
        self.now_ms() < self.cooldown_until_ms.load(Ordering::Acquire)
    }

    pub fn set_cooldown(&self, secs: u64) {
        let until = self.now_ms().saturating_add(secs.saturating_mul(1000));
        self.cooldown_until_ms.store(until, Ordering::Release);
    }

    pub fn update_rate_limit_headers(&self, headers: &ReqHeaderMap) {
        if let Some(rem) = headers
            .get("x-ratelimit-remaining-requests")
            .or_else(|| headers.get("anthropic-ratelimit-requests-remaining"))
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
        {
            self.remaining_rpm.store(rem, Ordering::Relaxed);
        }
    }

    pub fn set_gpu_telemetry(&self, kv_usage_ratio: f64, waiting_requests: u64) {
        let clamped = kv_usage_ratio.clamp(0.0, 1.0);
        self.gpu_kv_cache_usage_bps
            .store((clamped * 10_000.0).round() as u64, Ordering::Relaxed);
        self.gpu_waiting_requests
            .store(waiting_requests, Ordering::Relaxed);
    }

    pub fn gpu_kv_cache_usage_ratio(&self) -> f64 {
        self.gpu_kv_cache_usage_bps.load(Ordering::Relaxed) as f64 / 10_000.0
    }

    pub fn gpu_waiting_requests(&self) -> u64 {
        self.gpu_waiting_requests.load(Ordering::Relaxed)
    }

    pub fn is_gpu_saturated(&self) -> bool {
        self.gpu_kv_cache_usage_bps.load(Ordering::Relaxed) >= 9_000
            || self.gpu_waiting_requests.load(Ordering::Relaxed) >= 32
    }

    pub fn set_discovered_models(&self, models: Vec<String>) {
        if let Ok(mut guard) = self.discovered_models.write() {
            *guard = models;
        }
    }

    pub fn discovered_models(&self) -> Vec<String> {
        self.discovered_models
            .read()
            .map(|g| g.clone())
            .unwrap_or_default()
    }

    pub fn observe_ttft_ms(&self, ttft_ms: f64) {
        let sample_us = (ttft_ms.max(0.1) * 1000.0) as u64;
        let prev = self.ewma_ttft_us.load(Ordering::Relaxed);
        // Alpha = 0.25 EWMA
        let next = (prev * 3 + sample_us) / 4;
        self.ewma_ttft_us.store(next.max(100), Ordering::Relaxed);
    }

    pub fn inc_inflight(&self) {
        self.inflight.fetch_add(1, Ordering::Relaxed);
    }

    pub fn dec_inflight(&self) {
        self.inflight.fetch_sub(1, Ordering::Relaxed);
    }

    pub fn inflight_count(&self) -> usize {
        self.inflight.load(Ordering::Relaxed)
    }

    pub fn ewma_ttft_ms(&self) -> f64 {
        self.ewma_ttft_us.load(Ordering::Relaxed) as f64 / 1000.0
    }

    /// Lower score = healthier & faster endpoint. Factors in TTFT EWMA, active inflight,
    /// rate-limit cooldown, and live GPU KV-cache / queue saturation (LOOM-PROVIDER-006, 008).
    pub fn p2c_score(&self) -> f64 {
        let ttft_ms = self.ewma_ttft_ms();
        let inflight = self.inflight.load(Ordering::Relaxed) as f64;
        let cooldown_penalty = if self.is_cooled_down() { 1e9 } else { 0.0 };
        let rpm_penalty = if self.remaining_rpm.load(Ordering::Relaxed) < 5 {
            10_000.0
        } else {
            0.0
        };
        let kv_ratio = self.gpu_kv_cache_usage_ratio();
        let waiting = self.gpu_waiting_requests() as f64;
        let gpu_penalty = if self.is_gpu_saturated() {
            500_000.0 + kv_ratio * 10_000.0 + waiting * 100.0
        } else {
            kv_ratio * 250.0 + waiting * 40.0
        };
        cooldown_penalty
            + rpm_penalty
            + gpu_penalty
            + ((ttft_ms + 1.0) * (1.0 + inflight)) / self.weight
    }
}

/// Isolated provider entry with dedicated HTTP client pool (LOOM-RUST-014, LOOM-PROVIDER-001, LOOM-PROVIDER-009).
pub struct ResolvedProvider {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<SecretString>,
    pub extra_headers: HashMap<String, String>,
    pub http: reqwest::Client,
    pub api_version: Option<String>,
    pub region: Option<String>,
    pub gcp_project: Option<String>,
    pub aws_access_key: Option<SecretString>,
    pub aws_secret_key: Option<SecretString>,
    pub aws_session_token: Option<SecretString>,
}

pub struct ProviderRegistry {
    providers: HashMap<String, Arc<ResolvedProvider>>,
    tier_pools: HashMap<String, Vec<Arc<EndpointRuntime>>>,
    rr_counter: AtomicUsize,
}

impl ProviderRegistry {
    pub fn from_policy(policy: &RoutingPolicy, allow_private_upstreams: bool) -> Self {
        let mut providers = HashMap::new();
        let tls_cfg = crate::tls::TlsClientConfig::from_env();

        for (name, pcfg) in &policy.providers {
            if let Err(e) = validate_upstream_url(&pcfg.base_url, allow_private_upstreams) {
                tracing::error!(provider = %name, error = %e, "Skipping provider failing SSRF validation");
                continue;
            }
            let api_key = resolve_provider_secret(pcfg);
            let aws_access_key = resolve_env_secret(pcfg.aws_access_key_env.as_deref().or(
                if pcfg.kind == ProviderKind::Bedrock {
                    Some("AWS_ACCESS_KEY_ID")
                } else {
                    None
                },
            ));
            let aws_secret_key = resolve_env_secret(pcfg.aws_secret_key_env.as_deref().or(
                if pcfg.kind == ProviderKind::Bedrock {
                    Some("AWS_SECRET_ACCESS_KEY")
                } else {
                    None
                },
            ));
            let aws_session_token = resolve_env_secret(pcfg.aws_session_token_env.as_deref().or(
                if pcfg.kind == ProviderKind::Bedrock {
                    Some("AWS_SESSION_TOKEN")
                } else {
                    None
                },
            ));
            let client = build_isolated_provider_client(policy, pcfg, &tls_cfg);
            providers.insert(
                name.clone(),
                Arc::new(ResolvedProvider {
                    name: name.clone(),
                    kind: pcfg.kind,
                    base_url: pcfg.base_url.trim_end_matches('/').to_string(),
                    api_key,
                    extra_headers: pcfg.headers.clone(),
                    http: client,
                    api_version: pcfg.api_version.clone(),
                    region: pcfg.region.clone(),
                    gcp_project: pcfg.gcp_project.clone(),
                    aws_access_key,
                    aws_secret_key,
                    aws_session_token,
                }),
            );
        }

        // Ensure implicit default mock/openai-compat provider exists for v1 configs
        if !providers.contains_key("default") {
            let base_builder = reqwest::Client::builder()
                .pool_max_idle_per_host(256)
                .pool_idle_timeout(Duration::from_secs(policy.timeouts.pool_idle_timeout_secs))
                .tcp_keepalive(Duration::from_secs(policy.timeouts.tcp_keepalive_secs))
                .connect_timeout(Duration::from_millis(policy.timeouts.connect_timeout_ms))
                .tcp_nodelay(true);
            let builder = tls_cfg.apply_to_builder(base_builder).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "Falling back to default TLS client builder");
                reqwest::Client::builder().tcp_nodelay(true)
            });
            let client = builder.build().expect("default provider http client");
            providers.insert(
                "default".to_string(),
                Arc::new(ResolvedProvider {
                    name: "default".to_string(),
                    kind: ProviderKind::Mock,
                    base_url: String::new(),
                    api_key: None,
                    extra_headers: HashMap::new(),
                    http: client,
                    api_version: None,
                    region: None,
                    gcp_project: None,
                    aws_access_key: None,
                    aws_secret_key: None,
                    aws_session_token: None,
                }),
            );
        }

        let mut tier_pools: HashMap<String, Vec<Arc<EndpointRuntime>>> = HashMap::new();
        for (tier_name, tcfg) in &policy.tiers {
            let mut eps = Vec::new();
            if !tcfg.endpoints.is_empty() {
                for ep in &tcfg.endpoints {
                    if let Err(e) = validate_upstream_url(&ep.url, allow_private_upstreams) {
                        tracing::error!(tier = %tier_name, error = %e, "Skipping endpoint failing SSRF check");
                        continue;
                    }
                    let pname = ep
                        .provider
                        .clone()
                        .or_else(|| tcfg.provider.clone())
                        .unwrap_or_else(|| "default".to_string());
                    eps.push(Arc::new(EndpointRuntime::new(
                        ep.url.clone(),
                        pname,
                        ep.region.clone(),
                        ep.weight,
                    )));
                }
            } else {
                let pname = tcfg
                    .provider
                    .clone()
                    .unwrap_or_else(|| "default".to_string());
                let url = if tcfg.upstream_url.is_empty() {
                    providers
                        .get(&pname)
                        .map(|p| {
                            default_chat_url_for_provider(
                                p.kind,
                                &p.base_url,
                                &tcfg.model_id,
                                p.api_version.as_deref(),
                                p.region.as_deref(),
                                p.gcp_project.as_deref(),
                            )
                        })
                        .unwrap_or_default()
                } else {
                    tcfg.upstream_url.clone()
                };
                if !url.is_empty() {
                    if let Err(e) = validate_upstream_url(&url, allow_private_upstreams) {
                        tracing::error!(tier = %tier_name, error = %e, "Tier upstream URL failed SSRF validation");
                    } else {
                        eps.push(Arc::new(EndpointRuntime::new(url, pname, None, 1.0)));
                    }
                }
            }
            tier_pools.insert(tier_name.clone(), eps);
        }

        Self {
            providers,
            tier_pools,
            rr_counter: AtomicUsize::new(0),
        }
    }

    pub fn get_provider(&self, name: &str) -> Option<Arc<ResolvedProvider>> {
        self.providers
            .get(name)
            .or_else(|| self.providers.get("default"))
            .cloned()
    }

    /// Selects the healthiest endpoint for `tier` via Power-of-Two-Choices EWMA scoring,
    /// strictly honoring regional residency constraints if specified (LOOM-PROVIDER-006).
    pub fn select_endpoint(
        &self,
        tier: &str,
        preferred_region: Option<&str>,
    ) -> Option<Arc<EndpointRuntime>> {
        self.select_endpoint_with_affinity(tier, preferred_region, None, None, false, 1.25)
            .map(|(ep, _)| ep)
    }

    /// Selects an endpoint honoring regional constraints, sticky provider prefix affinity
    /// (`LOOM-CACHE-006`), and bounded-load HRW consistent hashing for KV-cache prefix reuse
    /// (`LOOM-CACHE-007`), automatically overflowing when a replica exceeds `load_factor_threshold`,
    /// is GPU-saturated (`>=90%` KV cache), or is rate-limit cooled down.
    ///
    /// Returns `(selected_endpoint, used_affinity)`.
    pub fn select_endpoint_with_affinity(
        &self,
        tier: &str,
        preferred_region: Option<&str>,
        prefix_hash: Option<u64>,
        sticky_url: Option<&str>,
        kv_affinity: bool,
        load_factor_threshold: f64,
    ) -> Option<(Arc<EndpointRuntime>, bool)> {
        let pool = self.tier_pools.get(tier)?;
        let eligible: Vec<&Arc<EndpointRuntime>> = match preferred_region {
            Some(reg) => pool
                .iter()
                .filter(|ep| ep.region.as_deref() == Some(reg))
                .collect(),
            None => pool.iter().collect(),
        };
        if eligible.is_empty() {
            return None;
        }
        if eligible.len() == 1 {
            return Some((Arc::clone(eligible[0]), sticky_url.is_some() || kv_affinity));
        }

        let total_inflight: usize = eligible.iter().map(|ep| ep.inflight_count()).sum();
        let avg_load = (total_inflight as f64 / eligible.len() as f64).max(1.0);
        let max_bounded_inflight = (avg_load * load_factor_threshold.max(1.0)).ceil() as usize;

        // 1. Sticky provider affinity from warm prefix cache (LOOM-CACHE-006)
        if let Some(target_url) = sticky_url {
            if let Some(ep) = eligible.iter().find(|e| e.url == target_url) {
                if !ep.is_cooled_down()
                    && !ep.is_gpu_saturated()
                    && ep.inflight_count() <= max_bounded_inflight
                {
                    return Some((Arc::clone(ep), true));
                }
            }
        }

        // 2. Bounded-load Rendezvous (HRW) consistent hashing over healthy replicas (LOOM-CACHE-007)
        if kv_affinity {
            if let Some(ph) = prefix_hash {
                let mut ranked: Vec<(u64, &Arc<EndpointRuntime>)> = eligible
                    .iter()
                    .map(|ep| (hrw_consistent_score(ph, &ep.url), *ep))
                    .collect();
                ranked.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));

                for (rank_idx, (_, ep)) in ranked.iter().enumerate() {
                    if !ep.is_cooled_down()
                        && !ep.is_gpu_saturated()
                        && ep.inflight_count() <= max_bounded_inflight
                    {
                        return Some((Arc::clone(ep), rank_idx == 0));
                    }
                }
                // All replicas exceeded bounded load or saturated: pick lowest P2C score
                let best = eligible
                    .iter()
                    .min_by(|a, b| a.p2c_score().total_cmp(&b.p2c_score()))?;
                return Some((Arc::clone(best), false));
            }
        }

        // 3. Default Power-of-Two-Choices (P2C) EWMA + GPU-saturation load balancing
        let idx_a = self.rr_counter.fetch_add(1, Ordering::Relaxed) % eligible.len();
        let idx_b = (idx_a + 1 + (idx_a / eligible.len())) % eligible.len();
        let a = eligible[idx_a];
        let b = eligible[idx_b];
        let chosen = if a.p2c_score() <= b.p2c_score() { a } else { b };
        Some((Arc::clone(chosen), false))
    }

    pub fn endpoints_for_tier(&self, tier: &str) -> Vec<Arc<EndpointRuntime>> {
        self.tier_pools.get(tier).cloned().unwrap_or_default()
    }

    pub fn all_endpoints(&self) -> Vec<Arc<EndpointRuntime>> {
        let mut out = Vec::new();
        for eps in self.tier_pools.values() {
            out.extend(eps.iter().cloned());
        }
        out
    }
}

fn hrw_consistent_score(prefix_hash: u64, endpoint_url: &str) -> u64 {
    let mut hasher = blake3::Hasher::new();
    hasher.update(&prefix_hash.to_le_bytes());
    hasher.update(b"|");
    hasher.update(endpoint_url.as_bytes());
    let digest = hasher.finalize();
    let b = digest.as_bytes();
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn resolve_env_secret(env_var: Option<&str>) -> Option<SecretString> {
    let var = env_var?;
    let val = std::env::var(var).ok()?;
    let trimmed = val.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(SecretString::new(trimmed))
    }
}

fn resolve_provider_secret(pcfg: &ProviderConfig) -> Option<SecretString> {
    if let Some(ref file_path) = pcfg.api_key_file {
        if let Ok(contents) = std::fs::read_to_string(file_path) {
            let trimmed = contents.trim().to_string();
            if !trimmed.is_empty() {
                return Some(SecretString::new(trimmed));
            }
        }
    }
    if let Some(ref env_var) = pcfg.api_key_env {
        if let Ok(val) = std::env::var(env_var) {
            let trimmed = val.trim().to_string();
            if !trimmed.is_empty() {
                return Some(SecretString::new(trimmed));
            }
        }
    }
    None
}

fn build_isolated_provider_client(
    policy: &RoutingPolicy,
    pcfg: &ProviderConfig,
    tls_cfg: &crate::tls::TlsClientConfig,
) -> reqwest::Client {
    let base = reqwest::Client::builder()
        .pool_max_idle_per_host(pcfg.pool_max_idle_per_host.unwrap_or(128))
        .pool_idle_timeout(Duration::from_secs(policy.timeouts.pool_idle_timeout_secs))
        .tcp_keepalive(Duration::from_secs(policy.timeouts.tcp_keepalive_secs))
        .connect_timeout(Duration::from_millis(policy.timeouts.connect_timeout_ms))
        .http2_adaptive_window(true)
        .tcp_nodelay(true);
    let builder = tls_cfg.apply_to_builder(base).unwrap_or_else(|e| {
        tracing::warn!(error = %e, "Falling back to default TLS client builder");
        reqwest::Client::builder().tcp_nodelay(true)
    });
    builder.build().expect("isolated provider http client")
}

pub fn default_chat_url(kind: ProviderKind, base_url: &str, model_id: &str) -> String {
    default_chat_url_for_provider(kind, base_url, model_id, None, None, None)
}

pub fn default_chat_url_for_provider(
    kind: ProviderKind,
    base_url: &str,
    model_id: &str,
    api_version: Option<&str>,
    region: Option<&str>,
    gcp_project: Option<&str>,
) -> String {
    let base = base_url.trim_end_matches('/');
    match kind {
        ProviderKind::Mock | ProviderKind::OpenAICompat => {
            if base.ends_with("/chat/completions") {
                base.to_string()
            } else {
                format!("{base}/v1/chat/completions")
            }
        }
        ProviderKind::Anthropic => {
            if base.ends_with("/v1/messages") {
                base.to_string()
            } else {
                format!("{base}/v1/messages")
            }
        }
        ProviderKind::Gemini => {
            format!("{base}/v1beta/models/{model_id}:generateContent")
        }
        ProviderKind::AzureOpenAI => {
            let ver = api_version.unwrap_or("2024-10-21");
            if base.contains("/deployments/") {
                if base.contains("api-version=") {
                    base.to_string()
                } else {
                    format!("{base}?api-version={ver}")
                }
            } else {
                format!("{base}/openai/deployments/{model_id}/chat/completions?api-version={ver}")
            }
        }
        ProviderKind::Bedrock => {
            if base.contains("/converse") {
                base.to_string()
            } else {
                format!("{base}/model/{model_id}/converse")
            }
        }
        ProviderKind::VertexAI => {
            if base.contains(":generateContent") {
                base.to_string()
            } else {
                let loc = region.unwrap_or("us-central1");
                let proj = gcp_project.unwrap_or("default-project");
                format!(
                    "{base}/v1/projects/{proj}/locations/{loc}/publishers/google/models/{model_id}:generateContent"
                )
            }
        }
    }
}

/// Translates an OpenAI `ChatCompletionRequest` into an AWS Bedrock Converse API payload (`LOOM-PROVIDER-009`).
pub fn translate_request_to_bedrock_converse(req: &ChatCompletionRequest) -> Value {
    let mut system_blocks = Vec::new();
    let mut messages = Vec::new();

    for m in &req.messages {
        let role = m.role.trim().to_ascii_lowercase();
        let text = match &m.content {
            Value::String(s) => s.clone(),
            Value::Array(items) => items
                .iter()
                .filter_map(|i| i.get("text").and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join("\n"),
            other => other.to_string(),
        };
        if role == "system" || role == "developer" {
            if !text.is_empty() {
                system_blocks.push(json!({"text": text}));
            }
            continue;
        }
        messages.push(json!({
            "role": if role == "assistant" { "assistant" } else { "user" },
            "content": [{"text": text}]
        }));
    }

    let mut inference_cfg = serde_json::Map::new();
    if let Some(max_tok) = req.max_completion_tokens.or(req.max_tokens) {
        inference_cfg.insert("maxTokens".into(), json!(max_tok));
    }
    if let Some(temp) = req.temperature {
        inference_cfg.insert("temperature".into(), json!(temp));
    }

    let mut payload = json!({
        "messages": messages,
    });
    if !system_blocks.is_empty() {
        payload["system"] = Value::Array(system_blocks);
    }
    if !inference_cfg.is_empty() {
        payload["inferenceConfig"] = Value::Object(inference_cfg);
    }
    payload
}

/// Translates an AWS Bedrock Converse API JSON response back into standard OpenAI chat.completion JSON (`LOOM-PROVIDER-009`).
pub fn translate_bedrock_response_to_openai(bedrock_json: &Value, model_id: &str) -> Value {
    let content = bedrock_json
        .pointer("/output/message/content")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("")
        })
        .unwrap_or_default();
    let input_tokens = bedrock_json
        .pointer("/usage/inputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let output_tokens = bedrock_json
        .pointer("/usage/outputTokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let stop_reason = match bedrock_json.get("stopReason").and_then(|v| v.as_str()) {
        Some("max_tokens") => "length",
        Some("tool_use") => "tool_calls",
        _ => "stop",
    };

    json!({
        "id": format!("chatcmpl-bedrock-{}", uuid::Uuid::new_v4()),
        "object": "chat.completion",
        "model": model_id,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": content,
            },
            "finish_reason": stop_reason,
        }],
        "usage": {
            "prompt_tokens": input_tokens,
            "completion_tokens": output_tokens,
            "total_tokens": input_tokens + output_tokens,
        }
    })
}

/// Translates an OpenAI `ChatCompletionRequest` into an Anthropic `/v1/messages` JSON payload
/// (LOOM-PROVIDER-002).
pub fn translate_request_to_anthropic(req: &ChatCompletionRequest, model_id: &str) -> Value {
    translate_request_to_anthropic_with_cache(req, model_id, false)
}

/// Translates an OpenAI `ChatCompletionRequest` into Anthropic `/v1/messages` JSON, optionally
/// injecting `cache_control: {"type": "ephemeral"}` breakpoints on system prompt, tool definitions,
/// and prefix message boundaries for recurring long prefixes (LOOM-CACHE-006).
pub fn translate_request_to_anthropic_with_cache(
    req: &ChatCompletionRequest,
    model_id: &str,
    inject_prompt_cache: bool,
) -> Value {
    let mut system_parts = Vec::new();
    let mut messages = Vec::new();

    for m in &req.messages {
        let role = m.role.trim().to_ascii_lowercase();
        if role == "system" || role == "developer" {
            if let Some(s) = m.content.as_str() {
                system_parts.push(s.to_string());
            }
            continue;
        }
        if role == "tool" {
            let tool_use_id = m.tool_call_id.clone().unwrap_or_else(|| "tool_call".into());
            let content_str = match &m.content {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            messages.push(json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content_str
                }]
            }));
            continue;
        }
        let mut content_blocks = Vec::new();
        match &m.content {
            Value::String(s) if !s.is_empty() => {
                content_blocks.push(json!({"type": "text", "text": s}));
            }
            Value::Array(items) => {
                for item in items {
                    if item.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                            content_blocks.push(json!({"type": "text", "text": t}));
                        }
                    } else if let Some(url) =
                        item.pointer("/image_url/url").and_then(|v| v.as_str())
                    {
                        if let Some((meta, b64)) = url
                            .strip_prefix("data:")
                            .and_then(|r| r.split_once(";base64,"))
                        {
                            content_blocks.push(json!({
                                "type": "image",
                                "source": {"type": "base64", "media_type": meta, "data": b64}
                            }));
                        }
                    }
                }
            }
            _ => {}
        }
        if let Some(Value::Array(tcs)) = &m.tool_calls {
            for tc in tcs {
                let id = tc.get("id").and_then(|v| v.as_str()).unwrap_or("call");
                let name = tc
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("fn");
                let args_str = tc
                    .pointer("/function/arguments")
                    .and_then(|v| v.as_str())
                    .unwrap_or("{}");
                let input: Value = serde_json::from_str(args_str).unwrap_or_else(|_| json!({}));
                content_blocks.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input
                }));
            }
        }
        messages.push(json!({
            "role": if role == "assistant" { "assistant" } else { "user" },
            "content": content_blocks
        }));
    }

    if inject_prompt_cache && system_parts.is_empty() {
        // Place ephemeral cache breakpoint on the first non-empty user content block
        if let Some(first_msg) = messages.first_mut() {
            if let Some(blocks) = first_msg.get_mut("content").and_then(|v| v.as_array_mut()) {
                if let Some(last_block) = blocks.last_mut().and_then(|v| v.as_object_mut()) {
                    last_block.insert("cache_control".into(), json!({"type": "ephemeral"}));
                }
            }
        }
    }

    let mut payload = json!({
        "model": model_id,
        "max_tokens": req.max_completion_tokens.or(req.max_tokens).unwrap_or(4096),
        "messages": messages,
        "stream": req.stream,
    });
    if !system_parts.is_empty() {
        let joined = system_parts.join("\n\n");
        if inject_prompt_cache {
            payload["system"] = json!([{
                "type": "text",
                "text": joined,
                "cache_control": {"type": "ephemeral"}
            }]);
        } else {
            payload["system"] = Value::String(joined);
        }
    }
    if let Some(t) = req.temperature {
        payload["temperature"] = json!(t);
    }
    if let Some(tp) = req.top_p {
        payload["top_p"] = json!(tp);
    }
    if let Some(Value::Array(tools)) = req.extra.get("tools") {
        let mut anth_tools: Vec<Value> = tools
            .iter()
            .filter_map(|t| {
                let f = t.get("function")?;
                Some(json!({
                    "name": f.get("name")?.as_str()?,
                    "description": f.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                    "input_schema": f.get("parameters").cloned().unwrap_or_else(|| json!({"type": "object"}))
                }))
            })
            .collect();
        if !anth_tools.is_empty() {
            if inject_prompt_cache {
                if let Some(last_tool) = anth_tools.last_mut().and_then(|v| v.as_object_mut()) {
                    last_tool.insert("cache_control".into(), json!({"type": "ephemeral"}));
                }
            }
            payload["tools"] = Value::Array(anth_tools);
        }
    }
    payload
}

/// Translates an Anthropic `/v1/messages` JSON response into standard OpenAI `chat.completion` JSON.
pub fn translate_anthropic_response_to_openai(anth: &Value, fallback_model: &str) -> Value {
    let id = anth
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or("chatcmpl-anthropic");
    let model = anth
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or(fallback_model);

    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = anth.get("content").and_then(|v| v.as_array()) {
        for b in blocks {
            match b.get("type").and_then(|v| v.as_str()) {
                Some("text") => {
                    if let Some(t) = b.get("text").and_then(|v| v.as_str()) {
                        text_parts.push(t);
                    }
                }
                Some("tool_use") => {
                    let tc_id = b.get("id").and_then(|v| v.as_str()).unwrap_or("call_1");
                    let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("tool");
                    let input = b.get("input").cloned().unwrap_or_else(|| json!({}));
                    tool_calls.push(json!({
                        "id": tc_id,
                        "type": "function",
                        "function": {
                            "name": name,
                            "arguments": input.to_string()
                        }
                    }));
                }
                _ => {}
            }
        }
    }

    let stop_reason = match anth.get("stop_reason").and_then(|v| v.as_str()) {
        Some("tool_use") => "tool_calls",
        Some("max_tokens") => "length",
        _ => "stop",
    };

    let usage = anth.get("usage");
    let prompt_tokens = usage
        .and_then(|u| u.get("input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion_tokens = usage
        .and_then(|u| u.get("output_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_read = usage
        .and_then(|u| u.get("cache_read_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_write = usage
        .and_then(|u| u.get("cache_creation_input_tokens"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    let mut message = json!({
        "role": "assistant",
        "content": if text_parts.is_empty() && !tool_calls.is_empty() { Value::Null } else { Value::String(text_parts.join("")) }
    });
    if !tool_calls.is_empty() {
        message["tool_calls"] = Value::Array(tool_calls);
    }

    json!({
        "id": id,
        "object": "chat.completion",
        "created": 0,
        "model": model,
        "choices": [{
            "index": 0,
            "message": message,
            "finish_reason": stop_reason
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
            "cache_read_input_tokens": cached_read,
            "cache_creation_input_tokens": cached_write,
            "prompt_tokens_details": {"cached_tokens": cached_read}
        }
    })
}

/// Translates an OpenAI `ChatCompletionRequest` into a native Google Gemini `generateContent` JSON payload.
pub fn translate_request_to_gemini(req: &ChatCompletionRequest) -> Value {
    translate_request_to_gemini_with_cache(req, None)
}

/// Translates an OpenAI `ChatCompletionRequest` into Google Gemini `generateContent` JSON,
/// optionally attaching a Gemini Context Caching handle (`cachedContent`) (LOOM-CACHE-006).
pub fn translate_request_to_gemini_with_cache(
    req: &ChatCompletionRequest,
    cached_content_handle: Option<&str>,
) -> Value {
    let mut system_parts = Vec::new();
    let mut contents = Vec::new();

    for m in &req.messages {
        let role = m.role.trim().to_ascii_lowercase();
        if role == "system" || role == "developer" {
            if let Some(s) = m.content.as_str() {
                system_parts.push(json!({"text": s}));
            }
            continue;
        }
        let gemini_role = if role == "assistant" { "model" } else { "user" };
        let mut parts = Vec::new();
        match &m.content {
            Value::String(s) => parts.push(json!({"text": s})),
            Value::Array(items) => {
                for item in items {
                    if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                        parts.push(json!({"text": t}));
                    } else if let Some(url) =
                        item.pointer("/image_url/url").and_then(|v| v.as_str())
                    {
                        if let Some((mime, b64)) = url
                            .strip_prefix("data:")
                            .and_then(|r| r.split_once(";base64,"))
                        {
                            parts.push(json!({"inlineData": {"mimeType": mime, "data": b64}}));
                        }
                    }
                }
            }
            other if !other.is_null() => parts.push(json!({"text": other.to_string()})),
            _ => {}
        }
        contents.push(json!({"role": gemini_role, "parts": parts}));
    }

    let mut gen_cfg = serde_json::Map::new();
    if let Some(mt) = req.max_completion_tokens.or(req.max_tokens) {
        gen_cfg.insert("maxOutputTokens".into(), json!(mt));
    }
    if let Some(t) = req.temperature {
        gen_cfg.insert("temperature".into(), json!(t));
    }
    if let Some(tp) = req.top_p {
        gen_cfg.insert("topP".into(), json!(tp));
    }

    let mut payload = json!({ "contents": contents });
    if let Some(handle) = cached_content_handle {
        if !handle.trim().is_empty() {
            payload["cachedContent"] = Value::String(handle.trim().to_string());
        }
    }
    if !system_parts.is_empty() && cached_content_handle.is_none() {
        payload["systemInstruction"] = json!({"parts": system_parts});
    }
    if !gen_cfg.is_empty() {
        payload["generationConfig"] = Value::Object(gen_cfg);
    }
    payload
}

/// Serializes an OpenAI-compatible request augmented with `prompt_cache_key` for recurring long prefixes (LOOM-CACHE-006).
pub fn build_openai_payload_with_prompt_cache_key(
    req: &ChatCompletionRequest,
    model_id: &str,
    prompt_cache_key: &str,
) -> Value {
    let mut val =
        serde_json::to_value(req.as_upstream_view(model_id)).unwrap_or_else(|_| json!({}));
    if let Some(obj) = val.as_object_mut() {
        obj.entry("prompt_cache_key".to_string())
            .or_insert_with(|| Value::String(prompt_cache_key.to_string()));
    }
    val
}

/// Translates a native Google Gemini `generateContent` response into OpenAI `chat.completion` JSON.
pub fn translate_gemini_response_to_openai(gem: &Value, model_id: &str) -> Value {
    let mut text_parts = Vec::new();
    if let Some(parts) = gem
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
    {
        for p in parts {
            if let Some(t) = p.get("text").and_then(|v| v.as_str()) {
                text_parts.push(t);
            }
        }
    }
    let finish = match gem
        .pointer("/candidates/0/finishReason")
        .and_then(|v| v.as_str())
    {
        Some("MAX_TOKENS") => "length",
        _ => "stop",
    };

    let meta = gem.get("usageMetadata");
    let prompt_tokens = meta
        .and_then(|u| u.get("promptTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let completion_tokens = meta
        .and_then(|u| u.get("candidatesTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let cached_tokens = meta
        .and_then(|u| u.get("cachedContentTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let thoughts_tokens = meta
        .and_then(|u| u.get("thoughtsTokenCount"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);

    json!({
        "id": "chatcmpl-gemini",
        "object": "chat.completion",
        "created": 0,
        "model": model_id,
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": text_parts.join("")
            },
            "finish_reason": finish
        }],
        "usage": {
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
            "thoughts_token_count": thoughts_tokens,
            "prompt_tokens_details": {"cached_tokens": cached_tokens},
            "completion_tokens_details": {"reasoning_tokens": thoughts_tokens}
        }
    })
}

/// Loads bundled offline pricing catalog for model pricing/capability defaults (LOOM-PROVIDER-007).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CatalogModel {
    pub provider: String,
    pub context_window: usize,
    pub input_cost_per_1m_usd: f64,
    pub cached_input_read_per_1m_usd: f64,
    pub cached_input_write_per_1m_usd: f64,
    pub output_cost_per_1m_usd: f64,
    pub reasoning_output_per_1m_usd: f64,
    pub supports_vision: bool,
    pub supports_audio: bool,
    pub supports_tools: bool,
    pub supports_json_schema: bool,
    pub supports_reasoning: bool,
    pub supports_embeddings: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PricingCatalog {
    pub catalog_version: String,
    pub models: HashMap<String, CatalogModel>,
}

impl PricingCatalog {
    pub fn load_default() -> Option<Self> {
        let paths = [
            "configs/pricing_catalog.json",
            "../configs/pricing_catalog.json",
            "../../configs/pricing_catalog.json",
        ];
        for p in paths {
            if let Ok(raw) = std::fs::read_to_string(p) {
                if let Ok(cat) = serde_json::from_str::<Self>(&raw) {
                    return Some(cat);
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::EndpointConfig;
    use crate::types::ChatMessage;

    fn sample_req() -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: "auto".into(),
            messages: vec![
                ChatMessage {
                    role: "system".into(),
                    content: json!("Be concise."),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                },
                ChatMessage {
                    role: "user".into(),
                    content: json!("Explain Rust"),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                },
            ],
            stream: false,
            max_tokens: Some(128),
            max_completion_tokens: None,
            temperature: Some(0.2),
            top_p: None,
            seed: None,
            n: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn test_anthropic_and_gemini_roundtrip_translation() {
        let req = sample_req();
        let anth_req = translate_request_to_anthropic(&req, "claude-3-7-sonnet-latest");
        assert_eq!(anth_req["system"], "Be concise.");
        assert_eq!(anth_req["messages"][0]["role"], "user");

        let anth_resp = json!({
            "id": "msg_1",
            "model": "claude-3-7-sonnet-latest",
            "stop_reason": "end_turn",
            "content": [{"type": "text", "text": "Memory safe systems language."}],
            "usage": {"input_tokens": 12, "output_tokens": 6, "cache_read_input_tokens": 8}
        });
        let oai = translate_anthropic_response_to_openai(&anth_resp, "claude");
        assert_eq!(
            oai["choices"][0]["message"]["content"],
            "Memory safe systems language."
        );
        assert_eq!(oai["usage"]["prompt_tokens_details"]["cached_tokens"], 8);

        let gem_req = translate_request_to_gemini(&req);
        assert_eq!(
            gem_req["systemInstruction"]["parts"][0]["text"],
            "Be concise."
        );

        let gem_resp = json!({
            "candidates": [{"content": {"parts": [{"text": "Fast and safe."}]}, "finishReason": "STOP"}],
            "usageMetadata": {"promptTokenCount": 14, "candidatesTokenCount": 4, "thoughtsTokenCount": 3}
        });
        let oai_g = translate_gemini_response_to_openai(&gem_resp, "gemini-2.5-flash");
        assert_eq!(oai_g["choices"][0]["message"]["content"], "Fast and safe.");
        assert_eq!(
            oai_g["usage"]["completion_tokens_details"]["reasoning_tokens"],
            3
        );
    }

    #[test]
    fn test_p2c_ewma_shifts_away_from_slow_endpoint_and_respects_region() {
        let mut policy = RoutingPolicy::fallback_default("http://127.0.0.1:8081");
        policy.tiers.get_mut("local_small").unwrap().endpoints = vec![
            EndpointConfig {
                url: "http://127.0.0.1:18081/v1/chat/completions".into(),
                provider: None,
                region: Some("us-east".into()),
                weight: 1.0,
            },
            EndpointConfig {
                url: "http://127.0.0.1:18082/v1/chat/completions".into(),
                provider: None,
                region: Some("us-east".into()),
                weight: 1.0,
            },
            EndpointConfig {
                url: "http://127.0.0.1:18083/v1/chat/completions".into(),
                provider: None,
                region: Some("eu-west".into()),
                weight: 1.0,
            },
        ];

        let reg = ProviderRegistry::from_policy(&policy, true);
        let eps = reg.endpoints_for_tier("local_small");
        // Make endpoint 0 slow (500ms TTFT) and endpoint 1 fast (5ms TTFT)
        for _ in 0..15 {
            eps[0].observe_ttft_ms(500.0);
            eps[1].observe_ttft_ms(5.0);
        }
        let mut fast_picks = 0;
        for _ in 0..100 {
            let picked = reg.select_endpoint("local_small", Some("us-east")).unwrap();
            assert_eq!(picked.region.as_deref(), Some("us-east"));
            if picked.url.contains("18082") {
                fast_picks += 1;
            }
        }
        assert_eq!(fast_picks, 100);

        // EU region affinity strictly stays in eu-west
        let eu = reg.select_endpoint("local_small", Some("eu-west")).unwrap();
        assert_eq!(eu.region.as_deref(), Some("eu-west"));
    }

    #[test]
    fn test_secret_string_never_leaks_in_debug() {
        let s = SecretString::new("sk-super-secret-value".into());
        assert_eq!(format!("{s:?}"), "[REDACTED]");
    }

    #[test]
    fn test_anthropic_prompt_cache_breakpoints_injected_on_system_and_tools() {
        let mut req = sample_req();
        req.extra.insert(
            "tools".into(),
            json!([
                {"type": "function", "function": {"name": "search", "description": "Search docs", "parameters": {"type": "object"}}}
            ]),
        );
        let payload = translate_request_to_anthropic_with_cache(&req, "claude-3-7-sonnet", true);
        assert_eq!(payload["system"][0]["cache_control"]["type"], "ephemeral");
        assert_eq!(payload["tools"][0]["cache_control"]["type"], "ephemeral");
    }

    #[test]
    fn test_kv_cache_consistent_hash_affinity_and_bounded_load_overflow() {
        let mut policy = RoutingPolicy::fallback_default("http://127.0.0.1:8081");
        policy.tiers.get_mut("local_small").unwrap().endpoints = vec![
            EndpointConfig {
                url: "http://127.0.0.1:19001/v1/chat/completions".into(),
                provider: None,
                region: None,
                weight: 1.0,
            },
            EndpointConfig {
                url: "http://127.0.0.1:19002/v1/chat/completions".into(),
                provider: None,
                region: None,
                weight: 1.0,
            },
            EndpointConfig {
                url: "http://127.0.0.1:19003/v1/chat/completions".into(),
                provider: None,
                region: None,
                weight: 1.0,
            },
        ];

        let reg = ProviderRegistry::from_policy(&policy, true);
        let prefix_hash = 0xDEADBEEF_CAFEBABEu64;
        let (owner, used_aff) = reg
            .select_endpoint_with_affinity("local_small", None, Some(prefix_hash), None, true, 1.25)
            .unwrap();
        assert!(used_aff);

        // 100% deterministic (>95%) affinity under normal load
        let mut hits = 0;
        for _ in 0..100 {
            let (ep, aff) = reg
                .select_endpoint_with_affinity(
                    "local_small",
                    None,
                    Some(prefix_hash),
                    None,
                    true,
                    1.25,
                )
                .unwrap();
            if ep.url == owner.url && aff {
                hits += 1;
            }
        }
        assert_eq!(hits, 100);

        // Overload primary replica past load bound -> smoothly overflows to next ring neighbor!
        for _ in 0..10 {
            owner.inc_inflight();
        }
        let (overflow_ep, overflow_primary_aff) = reg
            .select_endpoint_with_affinity("local_small", None, Some(prefix_hash), None, true, 1.25)
            .unwrap();
        assert_ne!(overflow_ep.url, owner.url);
        assert!(!overflow_primary_aff);
    }
}
