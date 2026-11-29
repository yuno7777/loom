use dashmap::DashMap;
use redis::aio::ConnectionManager;
use redis::AsyncCommands;
use serde_json::Value;

use crate::types::{CachedPayload, ChatMessage};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKeys {
    pub full_key: String,
    pub prefix_key: String,
}

/// Normalizes a single message content value (trims whitespace on strings).
fn normalize_value(val: &Value) -> Value {
    match val {
        Value::String(s) => Value::String(s.trim().to_string()),
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_value).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut out = serde_json::Map::new();
            for k in keys {
                out.insert(k.clone(), normalize_value(&map[k]));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Produces deterministic canonical JSON for a slice of chat messages.
pub fn canonicalize_messages(messages: &[ChatMessage]) -> String {
    let norm: Vec<Value> = messages
        .iter()
        .map(|m| {
            serde_json::json!({
                "role": m.role.trim().to_ascii_lowercase(),
                "content": normalize_value(&m.content),
            })
        })
        .collect();
    serde_json::to_string(&norm).unwrap_or_default()
}

/// Computes `full_key` and `prefix_key` using `blake3`.
pub fn compute_cache_keys(
    tier_override: &str,
    stream: bool,
    messages: &[ChatMessage],
    prefix_window: usize,
) -> CacheKeys {
    let full_canonical = canonicalize_messages(messages);
    let mut full_hasher = blake3::Hasher::new();
    full_hasher.update(tier_override.trim().as_bytes());
    full_hasher.update(b"|");
    full_hasher.update(if stream { b"stream" } else { b"json" });
    full_hasher.update(b"|");
    full_hasher.update(full_canonical.as_bytes());
    let full_hash = full_hasher.finalize().to_hex();

    let window_len = messages.len().min(prefix_window.max(1));
    let prefix_canonical = canonicalize_messages(&messages[..window_len]);
    let prefix_hash = blake3::hash(prefix_canonical.as_bytes()).to_hex();

    CacheKeys {
        full_key: format!("loom:cache:full:{full_hash}"),
        prefix_key: format!("loom:cache:prefix:{prefix_hash}"),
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
}

impl PrefixCache {
    pub async fn connect_redis(
        redis_url: Option<&str>,
        enabled: bool,
        ttl_seconds: u64,
        prefix_window: usize,
    ) -> Self {
        if !enabled {
            return Self {
                backend: CacheBackend::Disabled,
                ttl_seconds,
                prefix_window,
            };
        }
        let Some(url) = redis_url else {
            return Self {
                backend: CacheBackend::Disabled,
                ttl_seconds,
                prefix_window,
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
                    }
                }
                Err(e) => {
                    tracing::warn!(%url, error = %e, "Redis connection failed; cache will fail-open");
                    Self {
                        backend: CacheBackend::Disabled,
                        ttl_seconds,
                        prefix_window,
                    }
                }
            },
            Err(e) => {
                tracing::warn!(%url, error = %e, "Invalid Redis URL; cache disabled");
                Self {
                    backend: CacheBackend::Disabled,
                    ttl_seconds,
                    prefix_window,
                }
            }
        }
    }

    pub fn in_memory(ttl_seconds: u64, prefix_window: usize) -> Self {
        Self {
            backend: CacheBackend::Memory(std::sync::Arc::new(DashMap::new())),
            ttl_seconds,
            prefix_window,
        }
    }

    pub fn disabled() -> Self {
        Self {
            backend: CacheBackend::Disabled,
            ttl_seconds: 3600,
            prefix_window: 4,
        }
    }

    pub fn is_redis_connected(&self) -> bool {
        matches!(
            self.backend,
            CacheBackend::Redis(_) | CacheBackend::Memory(_)
        )
    }

    pub fn keys(&self, tier_override: &str, stream: bool, messages: &[ChatMessage]) -> CacheKeys {
        compute_cache_keys(tier_override, stream, messages, self.prefix_window)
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

    #[test]
    fn test_blake3_key_determinism_and_normalization() {
        let m1 = vec![
            ChatMessage {
                role: "System ".into(),
                content: json!("  You are helpful.  "),
            },
            ChatMessage {
                role: "user".into(),
                content: json!("Hello world"),
            },
        ];
        let m2 = vec![
            ChatMessage {
                role: "system".into(),
                content: json!("You are helpful."),
            },
            ChatMessage {
                role: "USER".into(),
                content: json!("  Hello world  "),
            },
        ];

        let k1 = compute_cache_keys("auto", false, &m1, 4);
        let k2 = compute_cache_keys("auto", false, &m2, 4);
        assert_eq!(k1, k2);
        assert!(k1.full_key.starts_with("loom:cache:full:"));
        assert!(k1.prefix_key.starts_with("loom:cache:prefix:"));

        // Stream flag must change full_key
        let k3 = compute_cache_keys("auto", true, &m1, 4);
        assert_ne!(k1.full_key, k3.full_key);
        assert_eq!(k1.prefix_key, k3.prefix_key);
    }

    #[test]
    fn test_prefix_key_shared_across_turns() {
        let base = vec![
            ChatMessage {
                role: "system".into(),
                content: json!("Shared system prompt"),
            },
            ChatMessage {
                role: "user".into(),
                content: json!("Turn 1"),
            },
        ];
        let mut turn2a = base.clone();
        turn2a.push(ChatMessage {
            role: "user".into(),
            content: json!("Follow-up A"),
        });
        let mut turn2b = base.clone();
        turn2b.push(ChatMessage {
            role: "user".into(),
            content: json!("Follow-up B"),
        });

        let ka = compute_cache_keys("auto", false, &turn2a, 2);
        let kb = compute_cache_keys("auto", false, &turn2b, 2);
        assert_eq!(ka.prefix_key, kb.prefix_key);
        assert_ne!(ka.full_key, kb.full_key);
    }
}
