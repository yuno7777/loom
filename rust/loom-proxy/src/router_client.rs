use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::types::{BorrowedBrainDecideRequest, BrainDecideResponse, ChatCompletionRequest};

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

    /// Calls `loom_brain /v1/decide` with zero-clone serialization, deadline propagation,
    /// and cancellation support across both send and JSON body reads (LOOM-RUST-009, LOOM-REL-003).
    pub async fn decide(
        &self,
        req: &ChatCompletionRequest,
        request_id: &str,
        force_low_confidence: bool,
        remaining_budget: Duration,
        cancel_token: &CancellationToken,
    ) -> Result<BrainDecideResponse, DecideCancelled> {
        let payload = BorrowedBrainDecideRequest {
            messages: &req.messages,
            has_multimodal: req.has_multimodal(),
            request_id,
            force_low_confidence,
        };
        let effective_timeout = self
            .timeout
            .min(remaining_budget.max(Duration::from_millis(1)));

        let fut = self
            .http
            .post(&self.decide_url)
            .header("x-request-id", request_id)
            .timeout(effective_timeout)
            .json(&payload)
            .send();

        let resp_res = tokio::select! {
            _ = cancel_token.cancelled() => return Err(DecideCancelled),
            res = fut => res,
        };

        match resp_res {
            Ok(resp) if resp.status().is_success() => {
                let json_res = tokio::select! {
                    _ = cancel_token.cancelled() => return Err(DecideCancelled),
                    res = tokio::time::timeout(effective_timeout, resp.json::<BrainDecideResponse>()) => res,
                };
                match json_res {
                    Ok(Ok(decision)) => Ok(decision),
                    Ok(Err(e)) => {
                        tracing::warn!(error = %e, "Failed to parse loom_brain response; falling back to Tier 3 safe_default");
                        Ok(self.safe_default_response())
                    }
                    Err(_) => {
                        tracing::warn!("Timed out reading loom_brain JSON body; falling back to Tier 3 safe_default");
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
