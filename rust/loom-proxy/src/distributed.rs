//! Optional Redis-backed distributed state synchronization across horizontally scaled
//! `loom-proxy` replicas (`LOOM-RUST-013`, `LOOM-V4-006`).
//!
//! Supports standalone `redis://`, TLS `rediss://`, Sentinel/Cluster seed config parsing, and
//! synchronizes:
//! - Revoked virtual API key IDs (`SADD` / `SMEMBERS loom:dist:revoked_keys`)
//! - Shared tenant budget spend (`INCRBYFLOAT loom:dist:spend:<tenant>`)
//! - Shared circuit-breaker failure signals (`INCR loom:dist:cb_fail:<tier>` with short TTL)
//! - Atomic Lua multi-replica RPM + TPM rate limiting (`EVAL` single-RTT sliding window)
//!
//! Gracefully degrades to local-only operation when Redis is not configured or unreachable.

use redis::aio::ConnectionManager;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const REVOKED_KEYS_SET: &str = "loom:dist:revoked_keys";

/// Atomic single-RTT Lua sliding-window RPM + TPM rate limiter (`LOOM-V4-006`).
///
/// KEYS[1] = rpm key, KEYS[2] = tpm key
/// ARGV[1] = rpm_limit (0=unlimited), ARGV[2] = tpm_limit (0=unlimited),
/// ARGV[3] = est_tokens, ARGV[4] = window_secs
/// Returns {allowed (1|0), remaining_rpm, remaining_tpm}
const LUA_RATE_LIMIT_SCRIPT: &str = r#"
local rpm_limit = tonumber(ARGV[1])
local tpm_limit = tonumber(ARGV[2])
local est_tokens = tonumber(ARGV[3])
local ttl = tonumber(ARGV[4])

local cur_rpm = tonumber(redis.call('GET', KEYS[1]) or '0')
local cur_tpm = tonumber(redis.call('GET', KEYS[2]) or '0')

if rpm_limit > 0 and (cur_rpm + 1) > rpm_limit then
    return {0, 0, math.max(0, tpm_limit - cur_tpm)}
end
if tpm_limit > 0 and (cur_tpm + est_tokens) > tpm_limit then
    return {0, math.max(0, rpm_limit - cur_rpm), 0}
end

local new_rpm = redis.call('INCR', KEYS[1])
if new_rpm == 1 then
    redis.call('EXPIRE', KEYS[1], ttl)
end

local new_tpm = redis.call('INCRBY', KEYS[2], est_tokens)
if new_tpm == est_tokens then
    redis.call('EXPIRE', KEYS[2], ttl)
end

local rem_rpm = rpm_limit > 0 and math.max(0, rpm_limit - new_rpm) or 999999
local rem_tpm = tpm_limit > 0 and math.max(0, tpm_limit - new_tpm) or 999999999
return {1, rem_rpm, rem_tpm}
"#;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RedisTopologyMode {
    Standalone,
    TlsStandalone,
    Sentinel {
        master_name: String,
        nodes: Vec<String>,
    },
    Cluster {
        nodes: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct RedisTopologyConfig {
    pub primary_url: Option<String>,
    pub mode: RedisTopologyMode,
}

impl RedisTopologyConfig {
    /// Resolves Redis connection topology from `LOOM_REDIS_URL`, `LOOM_REDIS_CLUSTER_NODES`,
    /// and `LOOM_REDIS_SENTINEL_NODES` + `LOOM_REDIS_SENTINEL_MASTER` (`LOOM-V4-006`).
    pub fn from_url_and_env(url: Option<String>) -> Self {
        if let Ok(cluster_raw) = std::env::var("LOOM_REDIS_CLUSTER_NODES") {
            let nodes: Vec<String> = cluster_raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !nodes.is_empty() {
                let first = nodes[0].clone();
                return Self {
                    primary_url: Some(first),
                    mode: RedisTopologyMode::Cluster { nodes },
                };
            }
        }
        if let Ok(sentinel_raw) = std::env::var("LOOM_REDIS_SENTINEL_NODES") {
            let nodes: Vec<String> = sentinel_raw
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !nodes.is_empty() {
                let master = std::env::var("LOOM_REDIS_SENTINEL_MASTER")
                    .ok()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| "mymaster".to_string());
                let primary = url.or_else(|| nodes.first().cloned());
                return Self {
                    primary_url: primary,
                    mode: RedisTopologyMode::Sentinel {
                        master_name: master,
                        nodes,
                    },
                };
            }
        }
        let is_tls = url
            .as_deref()
            .is_some_and(|u| u.trim().starts_with("rediss://"));
        Self {
            primary_url: url,
            mode: if is_tls {
                RedisTopologyMode::TlsStandalone
            } else {
                RedisTopologyMode::Standalone
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DistributedRateDecision {
    pub allowed: bool,
    pub remaining_rpm: u64,
    pub remaining_tpm: u64,
}

#[derive(Clone)]
pub struct DistributedStateSync {
    enabled: bool,
    topology: RedisTopologyConfig,
    conn: Arc<RwLock<Option<ConnectionManager>>>,
    op_timeout: Duration,
}

impl DistributedStateSync {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            topology: RedisTopologyConfig {
                primary_url: None,
                mode: RedisTopologyMode::Standalone,
            },
            conn: Arc::new(RwLock::new(None)),
            op_timeout: Duration::from_millis(75),
        }
    }

    pub async fn connect(redis_url: Option<String>, enabled: bool) -> Self {
        if !enabled {
            return Self::disabled();
        }
        let topology = RedisTopologyConfig::from_url_and_env(redis_url);
        let Some(ref url) = topology.primary_url else {
            return Self::disabled();
        };
        let mut initial = None;
        if let Ok(client) = redis::Client::open(url.as_str()) {
            if let Ok(Ok(mgr)) =
                tokio::time::timeout(Duration::from_millis(250), ConnectionManager::new(client))
                    .await
            {
                initial = Some(mgr);
            }
        }
        Self {
            enabled: true,
            topology,
            conn: Arc::new(RwLock::new(initial)),
            op_timeout: Duration::from_millis(75),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn topology(&self) -> &RedisTopologyConfig {
        &self.topology
    }

    async fn get_conn(&self) -> Option<ConnectionManager> {
        if !self.enabled {
            return None;
        }
        if let Some(c) = self.conn.read().await.clone() {
            return Some(c);
        }
        let url = self.topology.primary_url.as_deref()?;
        let client = redis::Client::open(url).ok()?;
        let mgr = tokio::time::timeout(Duration::from_millis(200), ConnectionManager::new(client))
            .await
            .ok()?
            .ok()?;
        *self.conn.write().await = Some(mgr.clone());
        Some(mgr)
    }

    /// Atomically enforces cluster-wide tenant RPM + TPM limits across replicas via Redis Lua (`LOOM-V4-006`).
    /// Returns `None` on disabled/unreachable Redis so callers fail open cleanly to local limits.
    pub async fn check_distributed_rate_limit(
        &self,
        tenant_id: &str,
        est_tokens: u64,
        rpm_limit: u32,
        tpm_limit: u64,
    ) -> Option<DistributedRateDecision> {
        if rpm_limit == 0 && tpm_limit == 0 {
            return Some(DistributedRateDecision {
                allowed: true,
                remaining_rpm: u64::MAX,
                remaining_tpm: u64::MAX,
            });
        }
        let mut c = self.get_conn().await?;
        let rpm_key = format!("loom:rl:rpm:{tenant_id}");
        let tpm_key = format!("loom:rl:tpm:{tenant_id}");
        let script = redis::Script::new(LUA_RATE_LIMIT_SCRIPT);
        let mut invocation = script.key(&rpm_key);
        invocation
            .key(&tpm_key)
            .arg(rpm_limit as i64)
            .arg(tpm_limit as i64)
            .arg(est_tokens.max(1) as i64)
            .arg(60i64);
        let fut = invocation.invoke_async::<Vec<i64>>(&mut c);

        match tokio::time::timeout(self.op_timeout, fut).await {
            Ok(Ok(vals)) if vals.len() >= 3 => Some(DistributedRateDecision {
                allowed: vals[0] == 1,
                remaining_rpm: vals[1].max(0) as u64,
                remaining_tpm: vals[2].max(0) as u64,
            }),
            _ => None,
        }
    }

    /// Publishes a revoked API key ID to all replicas via Redis SET.
    pub async fn publish_revoked_key(&self, key_id: &str) -> bool {
        let Some(mut c) = self.get_conn().await else {
            return false;
        };
        let mut cmd = redis::cmd("SADD");
        cmd.arg(REVOKED_KEYS_SET).arg(key_id);
        matches!(
            tokio::time::timeout(self.op_timeout, cmd.query_async::<i64>(&mut c)).await,
            Ok(Ok(_))
        )
    }

    /// Fetches all revoked key IDs shared across replicas.
    pub async fn pull_revoked_keys(&self) -> Vec<String> {
        let Some(mut c) = self.get_conn().await else {
            return Vec::new();
        };
        let mut cmd = redis::cmd("SMEMBERS");
        cmd.arg(REVOKED_KEYS_SET);
        match tokio::time::timeout(self.op_timeout, cmd.query_async::<Vec<String>>(&mut c)).await {
            Ok(Ok(keys)) => keys,
            _ => Vec::new(),
        }
    }

    /// Atomically increments a tenant's shared spend counter across replicas and returns total USD.
    pub async fn record_tenant_spend_usd(&self, tenant_id: &str, delta_usd: f64) -> Option<f64> {
        if delta_usd <= 0.0 {
            return None;
        }
        let mut c = self.get_conn().await?;
        let key = format!("loom:dist:spend:{tenant_id}");
        let mut cmd = redis::cmd("INCRBYFLOAT");
        cmd.arg(&key).arg(delta_usd);
        tokio::time::timeout(self.op_timeout, cmd.query_async::<f64>(&mut c))
            .await
            .ok()?
            .ok()
    }

    /// Broadcasts a tier circuit-breaker failure increment with a 30s sliding TTL.
    pub async fn record_tier_failure(&self, tier: &str) -> Option<u64> {
        let mut c = self.get_conn().await?;
        let key = format!("loom:dist:cb_fail:{tier}");
        let mut pipe = redis::pipe();
        pipe.cmd("INCR").arg(&key);
        pipe.cmd("EXPIRE").arg(&key).arg(30);
        let res: Result<(u64, i64), _> =
            tokio::time::timeout(self.op_timeout, pipe.query_async(&mut c))
                .await
                .ok()?;
        res.ok().map(|(cnt, _)| cnt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_disabled_distributed_sync_fails_open_cleanly() {
        let sync = DistributedStateSync::disabled();
        assert!(!sync.is_enabled());
        assert!(!sync.publish_revoked_key("k1").await);
        assert!(sync.pull_revoked_keys().await.is_empty());
        assert!(sync.record_tenant_spend_usd("t1", 0.05).await.is_none());
        assert!(sync.record_tier_failure("local_small").await.is_none());
        assert!(sync
            .check_distributed_rate_limit("t1", 100, 10, 1000)
            .await
            .is_none());
    }

    #[test]
    fn test_redis_topology_detects_rediss_tls_scheme() {
        let tls_cfg = RedisTopologyConfig::from_url_and_env(Some(
            "rediss://user:pass@redis.internal:6380".into(),
        ));
        assert_eq!(tls_cfg.mode, RedisTopologyMode::TlsStandalone);
        let plain_cfg =
            RedisTopologyConfig::from_url_and_env(Some("redis://127.0.0.1:6379".into()));
        assert_eq!(plain_cfg.mode, RedisTopologyMode::Standalone);
    }
}
