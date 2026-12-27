use dashmap::DashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct CancellationRegistry {
    /// Maps `(tenant_id, session_id)` -> `(server_token_id, CancellationToken)` (LOOM-SEC-004).
    active: DashMap<(String, String), (u64, CancellationToken)>,
    next_token_id: AtomicU64,
}

pub struct RequestCancellationGuard {
    registry: Arc<CancellationRegistry>,
    scoped_key: Option<(String, String)>,
    token_id: u64,
    token: CancellationToken,
}

impl RequestCancellationGuard {
    pub fn token(&self) -> CancellationToken {
        self.token.clone()
    }
}

impl Drop for RequestCancellationGuard {
    fn drop(&mut self) {
        // Cancel token on drop (e.g., client TCP disconnect) and clean up registry if we are still current.
        self.token.cancel();
        if let Some(ref key) = self.scoped_key {
            self.registry
                .active
                .remove_if(key, |_, (tid, _)| *tid == self.token_id);
        }
    }
}

impl CancellationRegistry {
    pub fn new() -> Self {
        Self {
            active: DashMap::new(),
            next_token_id: AtomicU64::new(1),
        }
    }

    /// Registers a request scoped to `(tenant_id, session_id)` using a server-generated monotonic token ID.
    /// If the same tenant+session already has an older in-flight request, immediately cancels the older
    /// request's token and returns `(guard, true)`.
    pub fn register(
        self: &Arc<Self>,
        tenant_id: &str,
        session_id: Option<String>,
    ) -> (RequestCancellationGuard, bool) {
        let token = CancellationToken::new();
        let token_id = self.next_token_id.fetch_add(1, Ordering::Relaxed);
        let mut cancelled_prior = false;

        let scoped_key = session_id.map(|sid| (tenant_id.to_string(), sid));
        if let Some(ref key) = scoped_key {
            if let Some((_old_tid, old_token)) =
                self.active.insert(key.clone(), (token_id, token.clone()))
            {
                if !old_token.is_cancelled() {
                    old_token.cancel();
                    cancelled_prior = true;
                }
            }
        }

        let guard = RequestCancellationGuard {
            registry: Arc::clone(self),
            scoped_key,
            token_id,
            token,
        };
        (guard, cancelled_prior)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_superseding_session_cancels_prior_request_same_tenant() {
        let reg = Arc::new(CancellationRegistry::new());
        let (g1, c1) = reg.register("tenant-a", Some("sess-1".into()));
        assert!(!c1);
        assert!(!g1.token().is_cancelled());

        let (g2, c2) = reg.register("tenant-a", Some("sess-1".into()));
        assert!(c2);
        assert!(g1.token().is_cancelled());
        assert!(!g2.token().is_cancelled());

        drop(g1);
        // Dropping g1 must NOT remove g2 from the registry even if client reused X-Request-Id
        let (_g3, c3) = reg.register("tenant-a", Some("sess-1".into()));
        assert!(c3);
        assert!(g2.token().is_cancelled());
    }

    #[test]
    fn test_cross_tenant_session_isolation() {
        let reg = Arc::new(CancellationRegistry::new());
        let (ga, ca) = reg.register("tenant-a", Some("shared-sess".into()));
        assert!(!ca);

        let (gb, cb) = reg.register("tenant-b", Some("shared-sess".into()));
        assert!(!cb);
        assert!(!ga.token().is_cancelled());
        assert!(!gb.token().is_cancelled());
    }
}
