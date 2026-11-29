use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::types::{BrainDecideRequest, BrainDecideResponse, ChatCompletionRequest};

#[derive(Debug, Clone, Copy)]
pub struct DecideCancelled;

#[derive(Clone)]
pub struct RouterClient {
    http: reqwest::Client,
    decide_url: String,
    timeout: Duration,
    safe_default_tier: String,
}

impl RouterClient {
    pub fn new(
        http: reqwest::Client,
        brain_base_url: &str,
        timeout_ms: u64,
        safe_default_tier: String,
    ) -> Self {
        let trimmed = brain_base_url.trim_end_matches('/');
        Self {
            http,
            decide_url: format!("{trimmed}/v1/decide"),
            timeout: Duration::from_millis(timeout_ms),
            safe_default_tier,
        }
    }

    pub fn safe_default_response(&self) -> BrainDecideResponse {
        BrainDecideResponse {
            tier: self.safe_default_tier.clone(),
            decision_source: "safe_default".to_string(),
            confidence: 0.0,
            blocked: false,
            injection_probability: 0.0,
            latency_ms: 0.0,
            escalated: false,
            escalation_reason: Some("brain_unavailable_or_timeout".to_string()),
        }
    }

    /// Calls `loom_brain /v1/decide` with deadline and cancellation support.
    /// Falls back to Tier 3 `safe_default` on timeout or error (never fails the caller).
    /// Returns `Err(())` only if cancelled via `cancel_token`.
    pub async fn decide(
        &self,
        req: &ChatCompletionRequest,
        request_id: &str,
        force_low_confidence: bool,
        cancel_token: &CancellationToken,
    ) -> Result<BrainDecideResponse, DecideCancelled> {
        let payload = BrainDecideRequest {
            messages: req.messages.clone(),
            has_multimodal: req.has_multimodal(),
            request_id: request_id.to_string(),
            force_low_confidence,
        };

        let fut = self
            .http
            .post(&self.decide_url)
            .timeout(self.timeout)
            .json(&payload)
            .send();

        let resp_res = tokio::select! {
            _ = cancel_token.cancelled() => return Err(DecideCancelled),
            res = fut => res,
        };

        match resp_res {
            Ok(resp) if resp.status().is_success() => {
                match resp.json::<BrainDecideResponse>().await {
                    Ok(decision) => Ok(decision),
                    Err(e) => {
                        tracing::warn!(error = %e, "Failed to parse loom_brain response; falling back to Tier 3 safe_default");
                        Ok(self.safe_default_response())
                    }
                }
            }
            Ok(resp) => {
                tracing::warn!(status = %resp.status(), "loom_brain returned non-2xx; falling back to Tier 3 safe_default");
                Ok(self.safe_default_response())
            }
            Err(e) => {
                tracing::warn!(error = %e, "loom_brain request failed/timed out; falling back to Tier 3 safe_default");
                Ok(self.safe_default_response())
            }
        }
    }
}
