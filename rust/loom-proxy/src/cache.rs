use dashmap::DashMap;
use moka::future::Cache as MokaCache;
use redis::aio::{ConnectionManager, ConnectionManagerConfig};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{watch, RwLock};

use crate::config::{CachePolicy, CanonicalizationMode};
use crate::types::{CachedPayload, ChatCompletionRequest, ChatMessage};

/// Compact length-prefixed binary cache envelope magic (`LMC1`) avoiding double-JSON escaping
/// of large LLM completions and SSE frame payloads (LOOM-RUST-009).
const ENVELOPE_MAGIC: &[u8; 4] = b"LMC1";
/// LZ4-compressed binary envelope magic (`LMCZ`) for payloads >= compression_min_bytes (LOOM-CACHE-009).
const ENVELOPE_MAGIC_LZ4: &[u8; 4] = b"LMCZ";

#[derive(Debug, Clone, Deserialize, Serialize)]
struct CompactHeader {
    tier: String,
    is_stream: bool,
    prompt_tokens: u64,
    completion_tokens: u64,
}

pub fn approx_payload_bytes(p: &CachedPayload) -> usize {
    let base = 64 + p.tier.len();
    let json_b = p.json_body.as_ref().map(|s| s.len()).unwrap_or(0);
    let sse_b = p
        .sse_chunks
        .as_ref()
        .map(|v| v.iter().map(|s| s.len() + 24).sum::<usize>())
        .unwrap_or(0);
    base + json_b + sse_b
}

/// Encodes `CachedPayload` into compact binary `LMC1` format:
/// `[4B magic][4B header_len][header_json][4B item_count]([4B item_len][raw_utf8_bytes])*`
pub fn encode_cached_payload_raw(payload: &CachedPayload) -> Result<Vec<u8>, String> {
    let hdr = CompactHeader {
        tier: payload.tier.clone(),
        is_stream: payload.is_stream,
        prompt_tokens: payload.prompt_tokens,
        completion_tokens: payload.completion_tokens,
    };
    let hdr_bytes =
        serde_json::to_vec(&hdr).map_err(|e| format!("cache header serialize error: {e}"))?;

    let body_est = payload.json_body.as_ref().map(|s| s.len() + 4).unwrap_or(0)
        + payload
            .sse_chunks
            .as_ref()
            .map(|v| v.iter().map(|s| s.len() + 4).sum::<usize>())
            .unwrap_or(0);
    let mut out = Vec::with_capacity(12 + hdr_bytes.len() + body_est);
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&(hdr_bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(&hdr_bytes);

    if payload.is_stream {
        let chunks = payload.sse_chunks.as_deref().unwrap_or(&[]);
        out.extend_from_slice(&(chunks.len() as u32).to_le_bytes());
        for c in chunks {
            let b = c.as_bytes();
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
    } else {
        let body = payload.json_body.as_deref().unwrap_or("{}");
        let b = body.as_bytes();
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    }
    Ok(out)
}

/// Encodes `CachedPayload` with optional LZ4 compression (`LMCZ`) when payload size >= `compression_min_bytes` (LOOM-CACHE-009).
pub fn encode_cached_payload_with_threshold(
    payload: &CachedPayload,
    compression_min_bytes: usize,
) -> Result<Vec<u8>, String> {
    let raw = encode_cached_payload_raw(payload)?;
    if compression_min_bytes > 0 && raw.len() >= compression_min_bytes {
        let compressed = lz4_flex::compress_prepend_size(&raw);
        if compressed.len() + 4 < raw.len() {
            let mut wrapped = Vec::with_capacity(4 + compressed.len());
            wrapped.extend_from_slice(ENVELOPE_MAGIC_LZ4);
            wrapped.extend_from_slice(&compressed);
            return Ok(wrapped);
        }
    }
    Ok(raw)
}

/// Default encoder using 1024-byte LZ4 compression threshold (small payloads remain `LMC1`).
pub fn encode_cached_payload(payload: &CachedPayload) -> Result<Vec<u8>, String> {
    encode_cached_payload_with_threshold(payload, 1024)
}

/// Decodes LZ4-compressed `LMCZ`, compact `LMC1`, or legacy JSON `CachedPayload`.
pub fn decode_cached_payload(raw: &[u8]) -> Result<CachedPayload, String> {
    if raw.len() >= 8 && &raw[..4] == ENVELOPE_MAGIC_LZ4 {
        let decompressed = lz4_flex::decompress_size_prepended(&raw[4..])
            .map_err(|e| format!("lz4 cache decompress error: {e}"))?;
        return decode_cached_payload_uncompressed(&decompressed);
    }
    decode_cached_payload_uncompressed(raw)
}

fn decode_cached_payload_uncompressed(raw: &[u8]) -> Result<CachedPayload, String> {
    if raw.len() >= 12 && &raw[..4] == ENVELOPE_MAGIC {
        let hdr_len = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]) as usize;
        let hdr_end = 8usize
            .checked_add(hdr_len)
            .ok_or_else(|| "corrupt cache header len".to_string())?;
        if hdr_end + 4 > raw.len() {
            return Err("truncated cache envelope header".to_string());
        }
        let hdr: CompactHeader = serde_json::from_slice(&raw[8..hdr_end])
            .map_err(|e| format!("cache header deserialize error: {e}"))?;
        let count = u32::from_le_bytes([
            raw[hdr_end],
            raw[hdr_end + 1],
            raw[hdr_end + 2],
            raw[hdr_end + 3],
        ]) as usize;
        let mut cursor = hdr_end + 4;
        if hdr.is_stream {
            let mut frames = Vec::with_capacity(count.min(4096));
            for _ in 0..count {
                if cursor + 4 > raw.len() {
                    return Err("truncated SSE frame length".to_string());
                }
                let flen = u32::from_le_bytes([
                    raw[cursor],
                    raw[cursor + 1],
                    raw[cursor + 2],
                    raw[cursor + 3],
                ]) as usize;
                cursor += 4;
                if cursor + flen > raw.len() {
                    return Err("truncated SSE frame payload".to_string());
                }
                let s = std::str::from_utf8(&raw[cursor..cursor + flen])
                    .map_err(|e| format!("invalid UTF-8 in cached SSE frame: {e}"))?;
                frames.push(s.to_string());
                cursor += flen;
            }
            return Ok(CachedPayload {
                tier: hdr.tier,
                is_stream: true,
                json_body: None,
                sse_chunks: Some(frames),
                prompt_tokens: hdr.prompt_tokens,
                completion_tokens: hdr.completion_tokens,
            });
        } else {
            if count == 0 || cursor + 4 > raw.len() {
                return Err("truncated JSON body length".to_string());
            }
            let blen = u32::from_le_bytes([
                raw[cursor],
                raw[cursor + 1],
                raw[cursor + 2],
                raw[cursor + 3],
            ]) as usize;
            cursor += 4;
            if cursor + blen > raw.len() {
                return Err("truncated JSON body payload".to_string());
            }
            let s = std::str::from_utf8(&raw[cursor..cursor + blen])
                .map_err(|e| format!("invalid UTF-8 in cached JSON body: {e}"))?;
            return Ok(CachedPayload {
                tier: hdr.tier,
                is_stream: false,
                json_body: Some(s.to_string()),
                sse_chunks: None,
                prompt_tokens: hdr.prompt_tokens,
                completion_tokens: hdr.completion_tokens,
            });
        }
    }

    // Backwards-compatible fallback for legacy JSON entries
    serde_json::from_slice(raw).map_err(|e| format!("cache deserialize error: {e}"))
}

/// Parsed HTTP `Cache-Control` request directives (LOOM-CACHE-009).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheControlDirectives {
    pub no_store: bool,
    pub no_cache: bool,
    pub max_age: Option<u64>,
}

impl CacheControlDirectives {
    pub fn parse(header_val: Option<&str>) -> Self {
        let mut out = Self::default();
        let Some(raw) = header_val else {
            return out;
        };
        for part in raw.split(',') {
            let tok = part.trim().to_ascii_lowercase();
            if tok == "no-store" {
                out.no_store = true;
            } else if tok == "no-cache" {
                out.no_cache = true;
            } else if let Some(val) = tok.strip_prefix("max-age=") {
                if let Ok(secs) = val.trim().parse::<u64>() {
                    out.max_age = Some(secs);
                }
            }
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeys {
    pub full_key: String,
    pub prefix_key: String,
    /// Hierarchical prefix boundaries ordered longest-first (e.g. len=min(n, window), n-1, ..., 2, 1) (LOOM-CACHE-003).
    pub prefix_keys: Vec<String>,
    /// Deterministic 64-bit affinity key over the stable conversation prefix for KV-cache consistent hashing (LOOM-CACHE-007).
    pub affinity_hash: u64,
}

fn canonicalize_value(val: &Value, mode: CanonicalizationMode) -> Value {
    match val {
        Value::String(s) => match mode {
            CanonicalizationMode::Strict => Value::String(s.clone()),
            CanonicalizationMode::TrimOuter => Value::String(s.trim().to_string()),
        },
        Value::Array(arr) => {
            Value::Array(arr.iter().map(|v| canonicalize_value(v, mode)).collect())
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize_value(&map[k], mode));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

pub fn canonicalize_messages(messages: &[ChatMessage], mode: CanonicalizationMode) -> String {
    let norm: Vec<Value> = messages
        .iter()
        .map(|m| {
            let mut obj = serde_json::Map::new();
            obj.insert(
                "role".to_string(),
                Value::String(m.role.trim().to_ascii_lowercase()),
            );
            obj.insert("content".to_string(), canonicalize_value(&m.content, mode));
            if let Some(ref name) = m.name {
                obj.insert("name".to_string(), Value::String(name.clone()));
            }
            if let Some(ref tc_id) = m.tool_call_id {
                obj.insert("tool_call_id".to_string(), Value::String(tc_id.clone()));
            }
            if let Some(ref tcs) = m.tool_calls {
                obj.insert("tool_calls".to_string(), canonicalize_value(tcs, mode));
            }
            if !m.extra.is_empty() {
                let mut extra_keys: Vec<&String> = m.extra.keys().collect();
                extra_keys.sort();
                let mut extra_obj = serde_json::Map::new();
                for k in extra_keys {
                    extra_obj.insert(k.clone(), canonicalize_value(&m.extra[k], mode));
                }
                obj.insert("extra".to_string(), Value::Object(extra_obj));
            }
            Value::Object(obj)
        })
        .collect();
    serde_json::to_string(&norm).unwrap_or_default()
}

fn canonical_params_json(req: &ChatCompletionRequest, mode: CanonicalizationMode) -> String {
    let mut params = serde_json::Map::new();
    params.insert(
        "model".to_string(),
        Value::String(req.model.trim().to_string()),
    );
    params.insert("stream".to_string(), Value::Bool(req.stream));
    if let Some(mt) = req.max_tokens {
        params.insert("max_tokens".to_string(), Value::from(mt));
    }
    if let Some(mct) = req.max_completion_tokens {
        params.insert("max_completion_tokens".to_string(), Value::from(mct));
    }
    if let Some(temp) = req.temperature {
        params.insert("temperature_bits".to_string(), Value::from(temp.to_bits()));
    }
    if let Some(tp) = req.top_p {
        params.insert("top_p_bits".to_string(), Value::from(tp.to_bits()));
    }
    if let Some(seed) = req.seed {
        params.insert("seed".to_string(), Value::from(seed));
    }
    if let Some(n) = req.n {
        params.insert("n".to_string(), Value::from(n));
    }
    let mut extra_keys: Vec<&String> = req.extra.keys().collect();
    extra_keys.sort();
    for k in extra_keys {
        if k == "stream_options" {
            continue;
        }
        params.insert(k.clone(), canonicalize_value(&req.extra[k], mode));
    }
    serde_json::to_string(&Value::Object(params)).unwrap_or_default()
}

fn hash_prefix_slice(
    ns: &str,
    r_ep: &str,
    messages: &[ChatMessage],
    mode: CanonicalizationMode,
) -> (String, u64) {
    let prefix_canonical = canonicalize_messages(messages, mode);
    let mut hasher = blake3::Hasher::new();
    hasher.update(b"loom:v2:prefix|");
    hasher.update(ns.as_bytes());
    hasher.update(b"|");
    hasher.update(r_ep.as_bytes());
    hasher.update(b"|");
    hasher.update(prefix_canonical.as_bytes());
    let digest = hasher.finalize();
    let bytes = digest.as_bytes();
    let hash_u64 = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    (
        format!("loom:v2:{ns}:{r_ep}:prefix:{}", digest.to_hex()),
        hash_u64,
    )
}

pub fn compute_cache_keys_v2(
    tenant_namespace: &str,
    routing_policy_epoch: &str,
    safety_policy_epoch: &str,
    req: &ChatCompletionRequest,
    prefix_window: usize,
    mode: CanonicalizationMode,
) -> CacheKeys {
    let ns = sanitize_key_segment(tenant_namespace);
    let r_ep = sanitize_key_segment(routing_policy_epoch);
    let s_ep = sanitize_key_segment(safety_policy_epoch);

    let full_canonical = canonicalize_messages(&req.messages, mode);
    let params_canonical = canonical_params_json(req, mode);

    let mut full_hasher = blake3::Hasher::new();
    full_hasher.update(b"loom:v2|");
    full_hasher.update(ns.as_bytes());
    full_hasher.update(b"|");
    full_hasher.update(r_ep.as_bytes());
    full_hasher.update(b"|");
    full_hasher.update(s_ep.as_bytes());
    full_hasher.update(b"|");
    full_hasher.update(params_canonical.as_bytes());
    full_hasher.update(b"|");
    full_hasher.update(full_canonical.as_bytes());
    let full_hash = full_hasher.finalize().to_hex();

    let n = req.messages.len();
    let max_window = prefix_window.max(1);
    let primary_len = n.min(max_window);
    let (primary_prefix_key, primary_u64) = if primary_len > 0 {
        hash_prefix_slice(&ns, &r_ep, &req.messages[..primary_len], mode)
    } else {
        hash_prefix_slice(&ns, &r_ep, &[], mode)
    };

    // Build deduplicated hierarchical prefix keys ordered longest-first:
    // min(n, window), min(n-1, window), 2, 1 so multi-turn conversations match shared
    // system prompts and earlier turns in a single pipelined Redis lookup (LOOM-CACHE-003).
    let mut lengths: Vec<usize> = Vec::with_capacity(4);
    if primary_len > 0 {
        lengths.push(primary_len);
    }
    if n > 1 {
        let prev = (n - 1).min(max_window);
        if prev > 0 && !lengths.contains(&prev) {
            lengths.push(prev);
        }
    }
    if n >= 2 && 2 <= max_window && !lengths.contains(&2) {
        lengths.push(2);
    }
    if n >= 1 && !lengths.contains(&1) {
        lengths.push(1);
    }
    lengths.sort_unstable_by(|a, b| b.cmp(a));

    let mut prefix_keys = Vec::with_capacity(lengths.len());
    let mut stable_affinity_hash = primary_u64;
    for len in lengths {
        if len == primary_len {
            prefix_keys.push(primary_prefix_key.clone());
            if len == 1 {
                stable_affinity_hash = primary_u64;
            }
        } else {
            let (k, h) = hash_prefix_slice(&ns, &r_ep, &req.messages[..len], mode);
            prefix_keys.push(k);
            // Anchor KV-cache affinity on the system prompt (len=1) if present, else shortest shared prefix
            if len == 1
                && req.messages.first().is_some_and(|m| {
                    m.role.eq_ignore_ascii_case("system")
                        || m.role.eq_ignore_ascii_case("developer")
                })
            {
                stable_affinity_hash = h;
            }
        }
    }
    if prefix_keys.is_empty() {
        prefix_keys.push(primary_prefix_key.clone());
    }

    CacheKeys {
        full_key: format!("loom:v2:{ns}:{r_ep}:{s_ep}:full:{full_hash}"),
        prefix_key: primary_prefix_key,
        prefix_keys,
        affinity_hash: stable_affinity_hash,
    }
}

fn sanitize_key_segment(seg: &str) -> String {
    let clean: String = seg
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "default".to_string()
    } else {
        clean
    }
}

/// Outcome broadcast by a single-flight leader to coalesced followers (LOOM-CACHE-004).
#[derive(Clone)]
pub enum CoalescedOutcome {
    Success(Arc<CachedPayload>),
    Failed,
}

pub enum SingleFlightSlot {
    Leader(SingleFlightLeaderGuard),
    Follower(watch::Receiver<Option<CoalescedOutcome>>),
}

pub struct SingleFlightLeaderGuard {
    key: String,
    inflight: Arc<DashMap<String, Arc<watch::Sender<Option<CoalescedOutcome>>>>>,
    sender: Arc<watch::Sender<Option<CoalescedOutcome>>>,
    completed: bool,
}

impl SingleFlightLeaderGuard {
    pub fn publish_success(mut self, payload: Arc<CachedPayload>) {
        self.completed = true;
        self.inflight.remove(&self.key);
        let _ = self.sender.send(Some(CoalescedOutcome::Success(payload)));
    }
}

impl Drop for SingleFlightLeaderGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.inflight.remove(&self.key);
            let _ = self.sender.send(Some(CoalescedOutcome::Failed));
        }
    }
}

/// Lock-free / sharded per-key single-flight coalescing group preventing cold-cache stampedes (LOOM-CACHE-004).
#[derive(Clone, Default)]
pub struct SingleFlightGroup {
    inflight: Arc<DashMap<String, Arc<watch::Sender<Option<CoalescedOutcome>>>>>,
}

impl SingleFlightGroup {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn try_join_or_lead(&self, key: String) -> SingleFlightSlot {
        use dashmap::mapref::entry::Entry;
        match self.inflight.entry(key.clone()) {
            Entry::Occupied(occ) => {
                let rx = occ.get().subscribe();
                SingleFlightSlot::Follower(rx)
            }
            Entry::Vacant(vac) => {
                let (tx, _rx) = watch::channel(None);
                let tx = Arc::new(tx);
                vac.insert(Arc::clone(&tx));
                SingleFlightSlot::Leader(SingleFlightLeaderGuard {
                    key,
                    inflight: Arc::clone(&self.inflight),
                    sender: tx,
                    completed: false,
                })
            }
        }
    }

    pub fn active_leaders(&self) -> usize {
        self.inflight.len()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheHitSource {
    L1,
    L2,
}

#[derive(Debug, Clone)]
pub enum CacheLookupResult {
    FullHit {
        payload: Arc<CachedPayload>,
        source: CacheHitSource,
    },
    PrefixHit {
        matched_key: String,
        sticky_endpoint: Option<String>,
    },
    Miss,
}

#[derive(Clone)]
pub enum CacheBackend {
    Redis {
        url: String,
        conn: Arc<RwLock<Option<ConnectionManager>>>,
    },
    Memory(Arc<DashMap<String, Vec<u8>>>),
    Disabled,
}

#[derive(Clone)]
pub struct PrefixCache {
    backend: CacheBackend,
    l1: Option<MokaCache<String, Arc<CachedPayload>>>,
    l1_prefix_sticky: Option<MokaCache<String, String>>,
    tenant_epochs: Arc<DashMap<String, u64>>,
    ttl_seconds: u64,
    prefix_window: usize,
    canonicalization: CanonicalizationMode,
    redis_timeout: Duration,
    max_entry_bytes: usize,
    compression_min_bytes: usize,
}

fn build_l1_cache(
    max_bytes: usize,
    ttl_secs: u64,
) -> Option<MokaCache<String, Arc<CachedPayload>>> {
    if max_bytes == 0 {
        return None;
    }
    Some(
        MokaCache::builder()
            .max_capacity(max_bytes as u64)
            .weigher(|_k: &String, v: &Arc<CachedPayload>| {
                approx_payload_bytes(v).min(u32::MAX as usize) as u32
            })
            .time_to_live(Duration::from_secs(ttl_secs.max(1)))
            .build(),
    )
}

fn build_l1_prefix_cache(ttl_secs: u64) -> MokaCache<String, String> {
    MokaCache::builder()
        .max_capacity(16_384)
        .time_to_live(Duration::from_secs(ttl_secs.max(30)))
        .build()
}

async fn try_connect_redis_once(
    url: &str,
    connect_timeout: Duration,
    response_timeout: Duration,
) -> Result<ConnectionManager, String> {
    let client = redis::Client::open(url).map_err(|e| format!("invalid redis url: {e}"))?;
    let cfg = ConnectionManagerConfig::new()
        .set_connection_timeout(connect_timeout)
        .set_response_timeout(response_timeout);
    tokio::time::timeout(
        connect_timeout.saturating_add(Duration::from_millis(100)),
        ConnectionManager::new_with_config(client, cfg),
    )
    .await
    .map_err(|_| "redis initial connect timed out".to_string())?
    .map_err(|e| format!("redis connect failed: {e}"))
}

impl PrefixCache {
    pub async fn connect_redis(
        redis_url: Option<&str>,
        enabled: bool,
        ttl_seconds: u64,
        prefix_window: usize,
        canonicalization: CanonicalizationMode,
    ) -> Self {
        let mut policy = CachePolicy {
            enabled,
            ttl_seconds,
            prefix_window_messages: prefix_window,
            bypass_header: "X-Loom-Cache-Bypass".to_string(),
            canonicalization,
            cache_stochastic: false,
            max_entry_bytes: 256 * 1024,
            safety_policy_epoch: "1".to_string(),
            l1_max_memory_bytes: 64 * 1024 * 1024,
            l1_ttl_seconds: 60,
            redis_timeout_ms: 50,
            redis_connect_timeout_ms: 200,
            compression_min_bytes: 1024,
            tier_ttls: std::collections::HashMap::new(),
            prompt_cache_min_tokens: 1024,
            hide_cache_headers_for_unprivileged: false,
        };
        policy.enabled = enabled;
        Self::connect_with_policy(redis_url, &policy).await
    }

    pub async fn connect_with_policy(redis_url: Option<&str>, policy: &CachePolicy) -> Self {
        let redis_timeout = Duration::from_millis(policy.redis_timeout_ms.max(5));
        let connect_timeout = Duration::from_millis(policy.redis_connect_timeout_ms.max(20));

        if !policy.enabled {
            return Self {
                backend: CacheBackend::Disabled,
                l1: None,
                l1_prefix_sticky: None,
                tenant_epochs: Arc::new(DashMap::new()),
                ttl_seconds: policy.ttl_seconds,
                prefix_window: policy.prefix_window_messages,
                canonicalization: policy.canonicalization,
                redis_timeout,
                max_entry_bytes: policy.max_entry_bytes,
                compression_min_bytes: policy.compression_min_bytes,
            };
        }

        let l1 = build_l1_cache(policy.l1_max_memory_bytes, policy.l1_ttl_seconds);
        let l1_prefix_sticky = Some(build_l1_prefix_cache(policy.l1_ttl_seconds.max(300)));

        let Some(url) = redis_url else {
            return Self {
                backend: CacheBackend::Disabled,
                l1,
                l1_prefix_sticky,
                tenant_epochs: Arc::new(DashMap::new()),
                ttl_seconds: policy.ttl_seconds,
                prefix_window: policy.prefix_window_messages,
                canonicalization: policy.canonicalization,
                redis_timeout,
                max_entry_bytes: policy.max_entry_bytes,
                compression_min_bytes: policy.compression_min_bytes,
            };
        };

        let conn_slot = Arc::new(RwLock::new(None));
        match try_connect_redis_once(url, connect_timeout, redis_timeout).await {
            Ok(mgr) => {
                tracing::info!(%url, "Connected to Redis prefix cache (L1 + L2 pipelined)");
                *conn_slot.write().await = Some(mgr);
            }
            Err(e) => {
                tracing::warn!(%url, error = %e, "Redis unreachable at startup; failing open and spawning background reconnect loop");
            }
        }

        // Background self-healing reconnect loop (LOOM-CACHE-003)
        let reconnect_url = url.to_string();
        let reconnect_slot = Arc::clone(&conn_slot);
        tokio::spawn(async move {
            let mut backoff_ms = 500u64;
            loop {
                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                let has_conn = reconnect_slot.read().await.is_some();
                if has_conn {
                    backoff_ms = 2000;
                    continue;
                }
                match try_connect_redis_once(&reconnect_url, connect_timeout, redis_timeout).await {
                    Ok(mgr) => {
                        tracing::info!(url = %reconnect_url, "Background reconnect to Redis succeeded");
                        *reconnect_slot.write().await = Some(mgr);
                        backoff_ms = 2000;
                    }
                    Err(_) => {
                        backoff_ms = (backoff_ms.saturating_mul(2)).min(2000);
                    }
                }
            }
        });

        Self {
            backend: CacheBackend::Redis {
                url: url.to_string(),
                conn: conn_slot,
            },
            l1,
            l1_prefix_sticky,
            tenant_epochs: Arc::new(DashMap::new()),
            ttl_seconds: policy.ttl_seconds,
            prefix_window: policy.prefix_window_messages,
            canonicalization: policy.canonicalization,
            redis_timeout,
            max_entry_bytes: policy.max_entry_bytes,
            compression_min_bytes: policy.compression_min_bytes,
        }
    }

    pub fn in_memory(ttl_seconds: u64, prefix_window: usize) -> Self {
        Self::in_memory_with_l1(ttl_seconds, prefix_window, 16 * 1024 * 1024, 256 * 1024)
    }

    pub fn in_memory_with_l1(
        ttl_seconds: u64,
        prefix_window: usize,
        l1_max_memory_bytes: usize,
        max_entry_bytes: usize,
    ) -> Self {
        Self {
            backend: CacheBackend::Memory(Arc::new(DashMap::new())),
            l1: build_l1_cache(l1_max_memory_bytes, ttl_seconds),
            l1_prefix_sticky: Some(build_l1_prefix_cache(ttl_seconds)),
            tenant_epochs: Arc::new(DashMap::new()),
            ttl_seconds,
            prefix_window,
            canonicalization: CanonicalizationMode::Strict,
            redis_timeout: Duration::from_millis(50),
            max_entry_bytes,
            compression_min_bytes: 1024,
        }
    }

    pub fn disabled() -> Self {
        Self {
            backend: CacheBackend::Disabled,
            l1: None,
            l1_prefix_sticky: None,
            tenant_epochs: Arc::new(DashMap::new()),
            ttl_seconds: 3600,
            prefix_window: 4,
            canonicalization: CanonicalizationMode::Strict,
            redis_timeout: Duration::from_millis(50),
            max_entry_bytes: 256 * 1024,
            compression_min_bytes: 1024,
        }
    }

    /// O(1) instant tenant cache invalidation by bumping per-tenant generation epoch
    /// without KEYS/SCAN stalls or cross-tenant interference (LOOM-CACHE-010).
    pub async fn purge_tenant_epoch(&self, tenant_namespace: &str) -> u64 {
        let clean_ns = sanitize_key_segment(tenant_namespace);
        let mut next_epoch = {
            let mut entry = self.tenant_epochs.entry(clean_ns.clone()).or_insert(0);
            *entry += 1;
            *entry
        };
        if let CacheBackend::Redis { conn, .. } = &self.backend {
            let maybe_mgr = conn.read().await.clone();
            if let Some(mut mgr) = maybe_mgr {
                let redis_key = format!("loom:epoch:{clean_ns}");
                if let Ok(Ok(val)) = tokio::time::timeout(
                    self.redis_timeout,
                    redis::cmd("INCR")
                        .arg(&redis_key)
                        .query_async::<u64>(&mut mgr),
                )
                .await
                {
                    next_epoch = val.max(next_epoch);
                    self.tenant_epochs.insert(clean_ns, next_epoch);
                }
            }
        }
        next_epoch
    }

    pub fn current_tenant_epoch(&self, tenant_namespace: &str) -> u64 {
        let clean_ns = sanitize_key_segment(tenant_namespace);
        self.tenant_epochs.get(&clean_ns).map(|v| *v).unwrap_or(0)
    }

    pub fn is_redis_connected(&self) -> bool {
        match &self.backend {
            CacheBackend::Redis { conn, .. } => {
                conn.try_read().map(|g| g.is_some()).unwrap_or(false)
            }
            CacheBackend::Memory(_) => true,
            CacheBackend::Disabled => false,
        }
    }

    pub fn l1_weighted_size(&self) -> u64 {
        self.l1.as_ref().map(|c| c.weighted_size()).unwrap_or(0)
    }

    pub fn keys_v2(
        &self,
        tenant_namespace: &str,
        routing_policy_epoch: &str,
        safety_policy_epoch: &str,
        req: &ChatCompletionRequest,
    ) -> CacheKeys {
        let gen = self.current_tenant_epoch(tenant_namespace);
        let effective_ns = if gen == 0 {
            tenant_namespace.to_string()
        } else {
            format!("{tenant_namespace}_g{gen}")
        };
        compute_cache_keys_v2(
            &effective_ns,
            routing_policy_epoch,
            safety_policy_epoch,
            req,
            self.prefix_window,
            self.canonicalization,
        )
    }

    /// Unified L1 TinyLFU + single-RTT pipelined Redis L2 lookup checking `full_key` and all
    /// hierarchical `prefix_keys` simultaneously (LOOM-CACHE-003, LOOM-CACHE-005).
    pub async fn lookup_full_or_prefix(
        &self,
        keys: &CacheKeys,
    ) -> Result<CacheLookupResult, String> {
        // 1. Sub-microsecond bounded L1 TinyLFU lookup (0 Redis RTT!)
        if let Some(ref l1) = self.l1 {
            if let Some(payload) = l1.get(&keys.full_key).await {
                return Ok(CacheLookupResult::FullHit {
                    payload,
                    source: CacheHitSource::L1,
                });
            }
        }

        // 2. Check L2 backend in a single pipelined RTT
        match &self.backend {
            CacheBackend::Disabled => {
                if let Some(ref ps) = self.l1_prefix_sticky {
                    for pk in &keys.prefix_keys {
                        if let Some(sticky) = ps.get(pk).await {
                            return Ok(CacheLookupResult::PrefixHit {
                                matched_key: pk.clone(),
                                sticky_endpoint: extract_sticky_endpoint(&sticky),
                            });
                        }
                    }
                }
                Ok(CacheLookupResult::Miss)
            }
            CacheBackend::Memory(map) => {
                if let Some(raw) = map.get(&keys.full_key) {
                    let payload = Arc::new(decode_cached_payload(raw.value())?);
                    if let Some(ref l1) = self.l1 {
                        if approx_payload_bytes(&payload) <= self.max_entry_bytes {
                            l1.insert(keys.full_key.clone(), Arc::clone(&payload)).await;
                        }
                    }
                    return Ok(CacheLookupResult::FullHit {
                        payload,
                        source: CacheHitSource::L2,
                    });
                }
                for pk in &keys.prefix_keys {
                    if let Some(val) = map.get(pk) {
                        let s = String::from_utf8_lossy(val.value()).to_string();
                        return Ok(CacheLookupResult::PrefixHit {
                            matched_key: pk.clone(),
                            sticky_endpoint: extract_sticky_endpoint(&s),
                        });
                    }
                }
                Ok(CacheLookupResult::Miss)
            }
            CacheBackend::Redis { conn, .. } => {
                let maybe_mgr = conn.read().await.clone();
                let Some(mut mgr) = maybe_mgr else {
                    // Fail open when Redis hasn't reconnected yet, still checking L1 prefix sticky
                    if let Some(ref ps) = self.l1_prefix_sticky {
                        for pk in &keys.prefix_keys {
                            if let Some(sticky) = ps.get(pk).await {
                                return Ok(CacheLookupResult::PrefixHit {
                                    matched_key: pk.clone(),
                                    sticky_endpoint: extract_sticky_endpoint(&sticky),
                                });
                            }
                        }
                    }
                    return Ok(CacheLookupResult::Miss);
                };

                let mut pipe = redis::pipe();
                pipe.get(&keys.full_key);
                for pk in &keys.prefix_keys {
                    pipe.get(pk);
                }
                let res: Result<Vec<Option<Vec<u8>>>, String> = match tokio::time::timeout(
                    self.redis_timeout,
                    pipe.query_async(&mut mgr),
                )
                .await
                {
                    Ok(Ok(vals)) => Ok(vals),
                    Ok(Err(e)) => Err(format!("redis pipeline lookup error: {e}")),
                    Err(_) => Err(format!(
                        "redis lookup timed out after {}ms",
                        self.redis_timeout.as_millis()
                    )),
                };
                let vals = res?;
                if let Some(Some(raw_full)) = vals.first() {
                    let payload = Arc::new(decode_cached_payload(raw_full)?);
                    if let Some(ref l1) = self.l1 {
                        if approx_payload_bytes(&payload) <= self.max_entry_bytes {
                            l1.insert(keys.full_key.clone(), Arc::clone(&payload)).await;
                        }
                    }
                    return Ok(CacheLookupResult::FullHit {
                        payload,
                        source: CacheHitSource::L2,
                    });
                }
                for (idx, pk) in keys.prefix_keys.iter().enumerate() {
                    if let Some(Some(raw_prefix)) = vals.get(idx + 1) {
                        let s = String::from_utf8_lossy(raw_prefix).to_string();
                        if let Some(ref ps) = self.l1_prefix_sticky {
                            ps.insert(pk.clone(), s.clone()).await;
                        }
                        return Ok(CacheLookupResult::PrefixHit {
                            matched_key: pk.clone(),
                            sticky_endpoint: extract_sticky_endpoint(&s),
                        });
                    }
                }
                Ok(CacheLookupResult::Miss)
            }
        }
    }

    pub async fn get_full(&self, full_key: &str) -> Result<Option<CachedPayload>, String> {
        let dummy = CacheKeys {
            full_key: full_key.to_string(),
            prefix_key: String::new(),
            prefix_keys: vec![],
            affinity_hash: 0,
        };
        match self.lookup_full_or_prefix(&dummy).await? {
            CacheLookupResult::FullHit { payload, .. } => Ok(Some((*payload).clone())),
            _ => Ok(None),
        }
    }

    pub async fn check_prefix_hit(&self, prefix_key: &str) -> Result<bool, String> {
        let dummy = CacheKeys {
            full_key: "__loom_prefix_only_probe__".to_string(),
            prefix_key: prefix_key.to_string(),
            prefix_keys: vec![prefix_key.to_string()],
            affinity_hash: 0,
        };
        match self.lookup_full_or_prefix(&dummy).await? {
            CacheLookupResult::PrefixHit { .. } => Ok(true),
            _ => Ok(false),
        }
    }

    pub async fn put_full_and_prefix(
        &self,
        keys: &CacheKeys,
        payload: &CachedPayload,
    ) -> Result<(), String> {
        self.put_full_and_prefix_with_options(keys, payload, None, None)
            .await
    }

    /// Writes `full_key` and all hierarchical `prefix_keys` to L1 TinyLFU + pipelined L2 Redis in 1 RTT,
    /// enforcing `max_entry_bytes` and applying LZ4 compression when above `compression_min_bytes`
    /// (LOOM-CACHE-003, LOOM-CACHE-005, LOOM-CACHE-006, LOOM-CACHE-009).
    pub async fn put_full_and_prefix_with_options(
        &self,
        keys: &CacheKeys,
        payload: &CachedPayload,
        sticky_endpoint: Option<&str>,
        ttl_override_secs: Option<u64>,
    ) -> Result<(), String> {
        let raw_size = approx_payload_bytes(payload);
        if raw_size > self.max_entry_bytes {
            return Ok(());
        }

        let encoded = encode_cached_payload_with_threshold(payload, self.compression_min_bytes)?;
        if encoded.len() > self.max_entry_bytes {
            return Ok(());
        }

        let effective_ttl = ttl_override_secs.unwrap_or(self.ttl_seconds).max(1);
        let sticky_val = match sticky_endpoint {
            Some(ep) => format!("{}|{}", payload.tier, ep),
            None => payload.tier.clone(),
        };

        // Populate bounded L1 TinyLFU cache
        if let Some(ref l1) = self.l1 {
            l1.insert(keys.full_key.clone(), Arc::new(payload.clone()))
                .await;
        }
        if let Some(ref ps) = self.l1_prefix_sticky {
            for pk in &keys.prefix_keys {
                ps.insert(pk.clone(), sticky_val.clone()).await;
            }
        }

        match &self.backend {
            CacheBackend::Disabled => Ok(()),
            CacheBackend::Memory(map) => {
                map.insert(keys.full_key.clone(), encoded);
                for pk in &keys.prefix_keys {
                    map.insert(pk.clone(), sticky_val.as_bytes().to_vec());
                }
                Ok(())
            }
            CacheBackend::Redis { conn, .. } => {
                let maybe_mgr = conn.read().await.clone();
                let Some(mut mgr) = maybe_mgr else {
                    return Ok(());
                };
                // Single pipelined RTT for full_key + all hierarchical prefix_keys
                let mut pipe = redis::pipe();
                pipe.set_ex(&keys.full_key, encoded, effective_ttl).ignore();
                for pk in &keys.prefix_keys {
                    pipe.set_ex(pk, sticky_val.as_bytes(), effective_ttl)
                        .ignore();
                }
                tokio::time::timeout(self.redis_timeout, pipe.query_async::<()>(&mut mgr))
                    .await
                    .map_err(|_| {
                        format!(
                            "redis pipelined write timed out after {}ms",
                            self.redis_timeout.as_millis()
                        )
                    })?
                    .map_err(|e| format!("redis pipelined SETEX error: {e}"))?;
                Ok(())
            }
        }
    }

    pub async fn ping(&self) -> bool {
        match &self.backend {
            CacheBackend::Disabled => false,
            CacheBackend::Memory(_) => true,
            CacheBackend::Redis { conn, .. } => {
                let maybe_mgr = conn.read().await.clone();
                let Some(mut mgr) = maybe_mgr else {
                    return false;
                };
                tokio::time::timeout(
                    self.redis_timeout,
                    redis::cmd("PING").query_async::<String>(&mut mgr),
                )
                .await
                .map(|r| r.is_ok())
                .unwrap_or(false)
            }
        }
    }
}

fn extract_sticky_endpoint(raw: &str) -> Option<String> {
    raw.split_once('|')
        .map(|(_, ep)| ep.trim().to_string())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Instant;

    fn make_req(messages: Vec<ChatMessage>) -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: "auto".into(),
            messages,
            stream: false,
            max_tokens: None,
            max_completion_tokens: None,
            temperature: None,
            top_p: None,
            seed: None,
            n: None,
            extra: serde_json::Map::new(),
        }
    }

    fn msg(role: &str, content: Value) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content,
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn test_compact_binary_envelope_roundtrip_json_and_sse() {
        let json_payload = CachedPayload {
            tier: "local_small".into(),
            is_stream: false,
            json_body: Some(r#"{"choices":[{"message":{"content":"hello \"world\" 🚀"}}]}"#.into()),
            sse_chunks: None,
            prompt_tokens: 42,
            completion_tokens: 17,
        };
        let encoded = encode_cached_payload(&json_payload).unwrap();
        assert_eq!(&encoded[..4], b"LMC1");
        let decoded = decode_cached_payload(&encoded).unwrap();
        assert_eq!(decoded.json_body, json_payload.json_body);
        assert_eq!(decoded.prompt_tokens, 42);
        assert_eq!(decoded.completion_tokens, 17);

        let sse_payload = CachedPayload {
            tier: "local_medium".into(),
            is_stream: true,
            json_body: None,
            sse_chunks: Some(vec![
                "data: {\"delta\":\"a\"}\n\n".into(),
                "data: [DONE]\n\n".into(),
            ]),
            prompt_tokens: 10,
            completion_tokens: 2,
        };
        let enc_sse = encode_cached_payload(&sse_payload).unwrap();
        let dec_sse = decode_cached_payload(&enc_sse).unwrap();
        assert_eq!(dec_sse.sse_chunks, sse_payload.sse_chunks);
    }

    #[test]
    fn test_lz4_compression_ratio_and_speed_on_4kb_payload() {
        let repeated_json = format!(
            r#"{{"id":"chatcmpl-1","object":"chat.completion","choices":[{{"index":0,"message":{{"role":"assistant","content":"{}"}},"finish_reason":"stop"}}],"usage":{{"prompt_tokens":100,"completion_tokens":800}}}}"#,
            "Rust guarantees memory safety without garbage collection using ownership and borrowing. ".repeat(48)
        );
        assert!(repeated_json.len() > 4000);
        let payload = CachedPayload {
            tier: "local_medium".into(),
            is_stream: false,
            json_body: Some(repeated_json.clone()),
            sse_chunks: None,
            prompt_tokens: 100,
            completion_tokens: 800,
        };
        let raw = encode_cached_payload_raw(&payload).unwrap();
        let t0 = Instant::now();
        let compressed = encode_cached_payload(&payload).unwrap();
        let decoded = decode_cached_payload(&compressed).unwrap();
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(&compressed[..4], b"LMCZ");
        let ratio = 1.0 - (compressed.len() as f64 / raw.len() as f64);
        assert!(
            ratio >= 0.60,
            "expected >=60% compression ratio on 4KB JSON, got {:.1}% ({} -> {} bytes)",
            ratio * 100.0,
            raw.len(),
            compressed.len()
        );
        assert!(
            elapsed_ms < 5.0,
            "LZ4 roundtrip took too long: {elapsed_ms:.3} ms"
        );
        assert_eq!(decoded.json_body.as_deref(), Some(repeated_json.as_str()));
    }

    #[test]
    fn test_cache_control_parsing() {
        let d1 = CacheControlDirectives::parse(Some("no-store, max-age=120"));
        assert!(d1.no_store);
        assert!(!d1.no_cache);
        assert_eq!(d1.max_age, Some(120));

        let d2 = CacheControlDirectives::parse(Some("no-cache"));
        assert!(!d2.no_store);
        assert!(d2.no_cache);
        assert_eq!(d2.max_age, None);
    }

    #[test]
    fn test_hierarchical_prefix_keys_match_multi_turn_conversations() {
        let turn1 = make_req(vec![
            msg("system", json!("You are a Rust systems architect.")),
            msg("user", json!("Design a lock-free ring buffer.")),
        ]);
        let turn2 = make_req(vec![
            msg("system", json!("You are a Rust systems architect.")),
            msg("user", json!("Design a lock-free ring buffer.")),
            msg("assistant", json!("Here is an SPSC ring buffer...")),
            msg("user", json!("Now add memory ordering proofs.")),
        ]);
        let k1 = compute_cache_keys_v2("t1", "1.0", "1", &turn1, 4, CanonicalizationMode::Strict);
        let k2 = compute_cache_keys_v2("t1", "1.0", "1", &turn2, 4, CanonicalizationMode::Strict);

        assert_ne!(k1.full_key, k2.full_key);
        // k2's hierarchical prefix keys must overlap with k1's prefix keys (len=2 and len=1)
        assert!(
            k2.prefix_keys.iter().any(|pk| k1.prefix_keys.contains(pk)),
            "expected hierarchical prefix overlap across turns"
        );
        // System prompt affinity hash stays identical across turns!
        assert_eq!(k1.affinity_hash, k2.affinity_hash);
    }

    #[tokio::test]
    async fn test_l1_bounded_memory_and_max_entry_guard() {
        let cache = PrefixCache::in_memory_with_l1(60, 4, 4096, 1024);
        let req_big = make_req(vec![msg("user", json!("huge response"))]);
        let keys_big = cache.keys_v2("t1", "1.0", "1", &req_big);
        let big_payload = CachedPayload {
            tier: "local_small".into(),
            is_stream: false,
            json_body: Some("x".repeat(4096)),
            sse_chunks: None,
            prompt_tokens: 10,
            completion_tokens: 1000,
        };
        cache
            .put_full_and_prefix(&keys_big, &big_payload)
            .await
            .unwrap();
        // Oversized payload (> max_entry_bytes = 1024) must NOT be written
        assert!(cache.get_full(&keys_big.full_key).await.unwrap().is_none());

        // Small payload hits L1 with 0 L2 commands
        let req_small = make_req(vec![msg("user", json!("tiny"))]);
        let keys_small = cache.keys_v2("t1", "1.0", "1", &req_small);
        let small_payload = CachedPayload {
            tier: "local_small".into(),
            is_stream: false,
            json_body: Some(r#"{"ok":true}"#.into()),
            sse_chunks: None,
            prompt_tokens: 5,
            completion_tokens: 2,
        };
        cache
            .put_full_and_prefix_with_options(
                &keys_small,
                &small_payload,
                Some("http://vllm-1:8000/v1/chat/completions"),
                Some(30),
            )
            .await
            .unwrap();
        match cache.lookup_full_or_prefix(&keys_small).await.unwrap() {
            CacheLookupResult::FullHit { source, .. } => assert_eq!(source, CacheHitSource::L1),
            other => panic!("expected L1 FullHit, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn test_singleflight_coalesces_64_concurrent_callers_to_1_leader() {
        let sf = SingleFlightGroup::new();
        let leaders = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let followers = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut handles = Vec::new();

        for _ in 0..64 {
            let sf = sf.clone();
            let leaders = Arc::clone(&leaders);
            let followers = Arc::clone(&followers);
            handles.push(tokio::spawn(async move {
                match sf.try_join_or_lead("same-key".to_string()) {
                    SingleFlightSlot::Leader(guard) => {
                        leaders.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        guard.publish_success(Arc::new(CachedPayload {
                            tier: "local_small".into(),
                            is_stream: false,
                            json_body: Some(r#"{"id":"coalesced"}"#.into()),
                            sse_chunks: None,
                            prompt_tokens: 10,
                            completion_tokens: 5,
                        }));
                        "LEADER"
                    }
                    SingleFlightSlot::Follower(mut rx) => {
                        followers.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        while rx.borrow().is_none() {
                            rx.changed().await.unwrap();
                        }
                        let outcome = rx.borrow().clone().unwrap();
                        match outcome {
                            CoalescedOutcome::Success(p) => {
                                assert_eq!(p.json_body.as_deref(), Some(r#"{"id":"coalesced"}"#));
                                "COALESCED"
                            }
                            CoalescedOutcome::Failed => panic!("unexpected leader failure"),
                        }
                    }
                }
            }));
        }

        let mut coalesced_cnt = 0;
        for h in handles {
            if h.await.unwrap() == "COALESCED" {
                coalesced_cnt += 1;
            }
        }
        assert_eq!(leaders.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(followers.load(std::sync::atomic::Ordering::SeqCst), 63);
        assert_eq!(coalesced_cnt, 63);
        assert_eq!(sf.active_leaders(), 0);
    }

    #[test]
    fn test_strict_canonicalization_preserves_whitespace_and_sorts_keys() {
        let r1 = make_req(vec![msg("user", json!("  def foo():\n    pass"))]);
        let r2 = make_req(vec![msg("user", json!("def foo():\n    pass"))]);
        let k1 = compute_cache_keys_v2("t1", "1.0", "1", &r1, 4, CanonicalizationMode::Strict);
        let k2 = compute_cache_keys_v2("t1", "1.0", "1", &r2, 4, CanonicalizationMode::Strict);
        assert_ne!(k1.full_key, k2.full_key);

        let obj1 = make_req(vec![msg("User ", json!({"b": 1, "a": 2}))]);
        let obj2 = make_req(vec![msg("user", json!({"a": 2, "b": 1}))]);
        let ko1 = compute_cache_keys_v2("t1", "1.0", "1", &obj1, 4, CanonicalizationMode::Strict);
        let ko2 = compute_cache_keys_v2("t1", "1.0", "1", &obj2, 4, CanonicalizationMode::Strict);
        assert_eq!(ko1, ko2);
    }

    #[test]
    fn test_v2_keys_isolate_tenants_epochs_and_params() {
        let mut r1 = make_req(vec![msg("user", json!("Summarize"))]);
        r1.temperature = Some(0.0);
        r1.max_tokens = Some(16);

        let mut r2 = r1.clone();
        r2.max_tokens = Some(4096);

        let mut r3 = r1.clone();
        r3.extra
            .insert("response_format".into(), json!({"type": "json_object"}));

        let k_t1 =
            compute_cache_keys_v2("tenant-a", "1.0", "1", &r1, 4, CanonicalizationMode::Strict);
        let k_t2 =
            compute_cache_keys_v2("tenant-b", "1.0", "1", &r1, 4, CanonicalizationMode::Strict);
        let k_ep =
            compute_cache_keys_v2("tenant-a", "1.0", "2", &r1, 4, CanonicalizationMode::Strict);
        let k_mt =
            compute_cache_keys_v2("tenant-a", "1.0", "1", &r2, 4, CanonicalizationMode::Strict);
        let k_rf =
            compute_cache_keys_v2("tenant-a", "1.0", "1", &r3, 4, CanonicalizationMode::Strict);

        assert_ne!(k_t1.full_key, k_t2.full_key);
        assert_ne!(k_t1.prefix_key, k_t2.prefix_key);
        assert_ne!(k_t1.full_key, k_ep.full_key);
        assert_ne!(k_t1.full_key, k_mt.full_key);
        assert_ne!(k_t1.full_key, k_rf.full_key);
    }

    #[test]
    fn test_prefix_key_shared_across_turns() {
        let base = vec![
            msg("system", json!("Shared system prompt")),
            msg("user", json!("Turn 1")),
        ];
        let mut t2a = base.clone();
        t2a.push(msg("user", json!("Follow-up A")));
        let mut t2b = base.clone();
        t2b.push(msg("user", json!("Follow-up B")));

        let ka = compute_cache_keys_v2(
            "local",
            "1.0",
            "1",
            &make_req(t2a),
            2,
            CanonicalizationMode::Strict,
        );
        let kb = compute_cache_keys_v2(
            "local",
            "1.0",
            "1",
            &make_req(t2b),
            2,
            CanonicalizationMode::Strict,
        );
        assert_eq!(ka.prefix_key, kb.prefix_key);
        assert_ne!(ka.full_key, kb.full_key);
    }
}
