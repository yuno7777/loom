use dashmap::DashMap;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde_json::Value;

use crate::config::CanonicalizationMode;
use crate::types::{CachedPayload, ChatCompletionRequest, ChatMessage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeys {
    pub full_key: String,
    pub prefix_key: String,
}

/// Canonicalizes a JSON value with deterministic sorted object keys.
/// Under `Strict` mode (default, LOOM-CACHE-002), string bytes and whitespace are preserved verbatim.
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

/// Produces deterministic canonical JSON for a slice of chat messages, including tool metadata.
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
    // Include all response-affecting extra fields (tools, tool_choice, response_format, stop,
    // reasoning_effort, logit_bias, penalties, etc.), excluding transport-only stream_options.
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

/// Computes v2 tenant-isolated, policy-epoch-versioned `full_key` and `prefix_key` using `blake3`
/// covering all response-affecting parameters (LOOM-CACHE-001, LOOM-CACHE-002).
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

    let window_len = req.messages.len().min(prefix_window.max(1));
    let prefix_canonical = canonicalize_messages(&req.messages[..window_len], mode);
    let mut prefix_hasher = blake3::Hasher::new();
    prefix_hasher.update(b"loom:v2:prefix|");
    prefix_hasher.update(ns.as_bytes());
    prefix_hasher.update(b"|");
    prefix_hasher.update(r_ep.as_bytes());
    prefix_hasher.update(b"|");
    prefix_hasher.update(prefix_canonical.as_bytes());
    let prefix_hash = prefix_hasher.finalize().to_hex();

    CacheKeys {
        full_key: format!("loom:v2:{ns}:{r_ep}:{s_ep}:full:{full_hash}"),
        prefix_key: format!("loom:v2:{ns}:{r_ep}:prefix:{prefix_hash}"),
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

#[derive(Clone)]
pub enum CacheBackend {
    Redis(Box<ConnectionManager>),
    Memory(std::sync::Arc<DashMap<String, String>>),
    Disabled,
}

#[derive(Clone)]
pub struct PrefixCache {
    backend: CacheBackend,
    ttl_seconds: u64,
    prefix_window: usize,
    canonicalization: CanonicalizationMode,
}

impl PrefixCache {
    pub async fn connect_redis(
        redis_url: Option<&str>,
        enabled: bool,
        ttl_seconds: u64,
        prefix_window: usize,
        canonicalization: CanonicalizationMode,
    ) -> Self {
        if !enabled {
            return Self {
                backend: CacheBackend::Disabled,
                ttl_seconds,
                prefix_window,
                canonicalization,
            };
        }
        let Some(url) = redis_url else {
            return Self {
                backend: CacheBackend::Disabled,
                ttl_seconds,
                prefix_window,
                canonicalization,
            };
        };

        match redis::Client::open(url) {
            Ok(client) => match ConnectionManager::new(client).await {
                Ok(mgr) => {
                    tracing::info!(%url, "Connected to Redis prefix cache");
                    Self {
                        backend: CacheBackend::Redis(Box::new(mgr)),
                        ttl_seconds,
                        prefix_window,
                        canonicalization,
                    }
                }
                Err(e) => {
                    tracing::warn!(%url, error = %e, "Redis connection failed; cache will fail-open");
                    Self {
                        backend: CacheBackend::Disabled,
                        ttl_seconds,
                        prefix_window,
                        canonicalization,
                    }
                }
            },
            Err(e) => {
                tracing::warn!(%url, error = %e, "Invalid Redis URL; cache disabled");
                Self {
                    backend: CacheBackend::Disabled,
                    ttl_seconds,
                    prefix_window,
                    canonicalization,
                }
            }
        }
    }

    pub fn in_memory(ttl_seconds: u64, prefix_window: usize) -> Self {
        Self {
            backend: CacheBackend::Memory(std::sync::Arc::new(DashMap::new())),
            ttl_seconds,
            prefix_window,
            canonicalization: CanonicalizationMode::Strict,
        }
    }

    pub fn disabled() -> Self {
        Self {
            backend: CacheBackend::Disabled,
            ttl_seconds: 3600,
            prefix_window: 4,
            canonicalization: CanonicalizationMode::Strict,
        }
    }

    pub fn is_redis_connected(&self) -> bool {
        matches!(
            self.backend,
            CacheBackend::Redis(_) | CacheBackend::Memory(_)
        )
    }

    pub fn keys_v2(
        &self,
        tenant_namespace: &str,
        routing_policy_epoch: &str,
        safety_policy_epoch: &str,
        req: &ChatCompletionRequest,
    ) -> CacheKeys {
        compute_cache_keys_v2(
            tenant_namespace,
            routing_policy_epoch,
            safety_policy_epoch,
            req,
            self.prefix_window,
            self.canonicalization,
        )
    }

    pub async fn get_full(&self, full_key: &str) -> Result<Option<CachedPayload>, String> {
        match &self.backend {
            CacheBackend::Disabled => Ok(None),
            CacheBackend::Memory(map) => {
                if let Some(raw) = map.get(full_key) {
                    let payload: CachedPayload = serde_json::from_str(raw.value())
                        .map_err(|e| format!("cache deserialize error: {e}"))?;
                    Ok(Some(payload))
                } else {
                    Ok(None)
                }
            }
            CacheBackend::Redis(mgr) => {
                let mut conn = (**mgr).clone();
                let raw: Option<String> = conn
                    .get(full_key)
                    .await
                    .map_err(|e| format!("redis GET error: {e}"))?;
                match raw {
                    Some(s) => {
                        let payload: CachedPayload = serde_json::from_str(&s)
                            .map_err(|e| format!("cache deserialize error: {e}"))?;
                        Ok(Some(payload))
                    }
                    None => Ok(None),
                }
            }
        }
    }

    /// Checks whether `prefix_key` already exists in the cache (observing multi-turn prefix reuse).
    pub async fn check_prefix_hit(&self, prefix_key: &str) -> Result<bool, String> {
        match &self.backend {
            CacheBackend::Disabled => Ok(false),
            CacheBackend::Memory(map) => Ok(map.contains_key(prefix_key)),
            CacheBackend::Redis(mgr) => {
                let mut conn = (**mgr).clone();
                let exists: bool = conn
                    .exists(prefix_key)
                    .await
                    .map_err(|e| format!("redis EXISTS error: {e}"))?;
                Ok(exists)
            }
        }
    }

    pub async fn put_full_and_prefix(
        &self,
        keys: &CacheKeys,
        payload: &CachedPayload,
    ) -> Result<(), String> {
        let serialized =
            serde_json::to_string(payload).map_err(|e| format!("cache serialize error: {e}"))?;

        match &self.backend {
            CacheBackend::Disabled => Ok(()),
            CacheBackend::Memory(map) => {
                map.insert(keys.full_key.clone(), serialized);
                map.insert(keys.prefix_key.clone(), payload.tier.clone());
                Ok(())
            }
            CacheBackend::Redis(mgr) => {
                let mut conn = (**mgr).clone();
                let _: () = conn
                    .set_ex(&keys.full_key, serialized, self.ttl_seconds)
                    .await
                    .map_err(|e| format!("redis SETEX full error: {e}"))?;
                let _: () = conn
                    .set_ex(&keys.prefix_key, &payload.tier, self.ttl_seconds)
                    .await
                    .map_err(|e| format!("redis SETEX prefix error: {e}"))?;
                Ok(())
            }
        }
    }

    pub async fn ping(&self) -> bool {
        match &self.backend {
            CacheBackend::Disabled => false,
            CacheBackend::Memory(_) => true,
            CacheBackend::Redis(mgr) => {
                let mut conn = (**mgr).clone();
                redis::cmd("PING")
                    .query_async::<String>(&mut conn)
                    .await
                    .is_ok()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn test_strict_canonicalization_preserves_whitespace_and_sorts_keys() {
        let r1 = make_req(vec![msg("user", json!("  def foo():\n    pass"))]);
        let r2 = make_req(vec![msg("user", json!("def foo():\n    pass"))]);
        let k1 = compute_cache_keys_v2("t1", "1.0", "1", &r1, 4, CanonicalizationMode::Strict);
        let k2 = compute_cache_keys_v2("t1", "1.0", "1", &r2, 4, CanonicalizationMode::Strict);
        assert_ne!(k1.full_key, k2.full_key);

        // JSON object key order inside content is canonicalized deterministically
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
