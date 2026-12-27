//! Optional Redis-backed distributed state synchronization across horizontally scaled
//! `loom-proxy` replicas (`LOOM-RUST-013`).
//!
//! Synchronizes:
//! - Revoked virtual API key IDs (`SADD` / `SMEMBERS loom:dist:revoked_keys`)
//! - Shared tenant budget spend (`INCRBYFLOAT loom:dist:spend:<tenant>`)
//! - Shared circuit-breaker failure signals (`INCR loom:dist:cb_fail:<tier>` with short TTL)
//!
//! Gracefully degrades to local-only operation when Redis is not configured or unreachable.

use redis::aio::ConnectionManager;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

const REVOKED_KEYS_SET: &str = "loom:dist:revoked_keys";

#[derive(Clone)]
pub struct DistributedStateSync {
    enabled: bool,
    redis_url: Option<String>,
    conn: Arc<RwLock<Option<ConnectionManager>>>,
    op_timeout: Duration,
}

impl DistributedStateSync {
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            redis_url: None,
            conn: Arc::new(RwLock::new(None)),
            op_timeout: Duration::from_millis(75),
        }
    }

    pub async fn connect(redis_url: Option<String>, enabled: bool) -> Self {
        if !enabled {
            return Self::disabled();
        }
        let Some(url) = redis_url else {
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
            redis_url: Some(url),
            conn: Arc::new(RwLock::new(initial)),
            op_timeout: Duration::from_millis(75),
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    async fn get_conn(&self) -> Option<ConnectionManager> {
        if !self.enabled {
            return None;
        }
        if let Some(c) = self.conn.read().await.clone() {
            return Some(c);
        }
        let url = self.redis_url.as_deref()?;
        let client = redis::Client::open(url).ok()?;
        let mgr = tokio::time::timeout(Duration::from_millis(200), ConnectionManager::new(client))
            .await
            .ok()?
            .ok()?;
        *self.conn.write().await = Some(mgr.clone());
        Some(mgr)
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
    }
}
