use dashmap::DashMap;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub struct CancellationRegistry {
    /// Maps `session_id` -> `(request_id, CancellationToken)`
    active: DashMap<String, (String, CancellationToken)>,
}

pub struct RequestCancellationGuard {
    registry: Arc<CancellationRegistry>,
    session_id: Option<String>,
    request_id: String,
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
        if let Some(ref sid) = self.session_id {
            self.registry
                .active
                .remove_if(sid, |_, (rid, _)| rid == &self.request_id);
        }
    }
}

impl CancellationRegistry {
    pub fn new() -> Self {
        Self {
            active: DashMap::new(),
        }
    }

    /// Registers a request. If `session_id` already has an older in-flight request,
    /// immediately cancels the older request's token and returns `(guard, true)`.
    pub fn register(
        self: &Arc<Self>,
        session_id: Option<String>,
        request_id: String,
    ) -> (RequestCancellationGuard, bool) {
        let token = CancellationToken::new();
        let mut cancelled_prior = false;

        if let Some(ref sid) = session_id {
            if let Some((_old_rid, old_token)) = self
                .active
                .insert(sid.clone(), (request_id.clone(), token.clone()))
            {
                if !old_token.is_cancelled() {
                    old_token.cancel();
                    cancelled_prior = true;
                }
            }
        }

        let guard = RequestCancellationGuard {
            registry: Arc::clone(self),
            session_id,
            request_id,
            token,
        };
        (guard, cancelled_prior)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_superseding_session_cancels_prior_request() {
        let reg = Arc::new(CancellationRegistry::new());
        let (g1, c1) = reg.register(Some("sess-1".into()), "req-1".into());
        assert!(!c1);
        assert!(!g1.token().is_cancelled());

        let (g2, c2) = reg.register(Some("sess-1".into()), "req-2".into());
        assert!(c2);
        assert!(g1.token().is_cancelled());
        assert!(!g2.token().is_cancelled());

        drop(g1);
        // Dropping g1 must NOT remove g2 from the registry
        let (_g3, c3) = reg.register(Some("sess-1".into()), "req-3".into());
        assert!(c3);
        assert!(g2.token().is_cancelled());
    }
}
