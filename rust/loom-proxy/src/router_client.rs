use serde::Serialize;
use serde_json::Value;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::types::{
    BorrowedBrainDecideRequest, BrainDecideResponse, ChatCompletionRequest, ChatMessage,
    RoutingMetadata,
};

const MAX_ROUTING_MSG_CHARS: usize = 8_192;
const MAX_CONCURRENT_FEEDBACK_TASKS: usize = 64;

#[derive(Debug, Clone, Copy)]
pub struct DecideCancelled;

#[derive(Debug, Clone, Serialize)]
pub struct FeedbackPayload {
    pub prompt: String,
    pub chosen_tier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub true_tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reward: Option<f64>,
    pub cancelled: bool,
    pub retried: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_ttft_ms: Option<f64>,
}

#[derive(Clone)]
pub struct RouterClient {
    http: reqwest::Client,
    decide_url: String,
    feedback_url: String,
    research_stats_url: String,
    timeout: Duration,
    safe_default_tier: String,
    internal_auth_token: Option<String>,
    feedback_permits: Arc<Semaphore>,
}

fn extract_routing_metadata(req: &ChatCompletionRequest) -> RoutingMetadata<'_> {
    let tool_count = req
        .extra
        .get("tools")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    let has_response_format_schema = req
        .extra
        .get("response_format")
        .and_then(|v| v.get("type"))
        .and_then(|v| v.as_str())
        .is_some_and(|t| matches!(t, "json_schema" | "json_object"));

    let mut mm_types = Vec::new();
    for m in &req.messages {
        if let Value::Array(parts) = &m.content {
            for p in parts {
                if let Some(t) = p.get("type").and_then(|v| v.as_str()) {
                    if matches!(t, "image_url" | "image" | "input_image")
                        && !mm_types.contains(&"image")
                    {
                        mm_types.push("image");
                    } else if matches!(t, "input_audio" | "audio") && !mm_types.contains(&"audio") {
                        mm_types.push("audio");
                    } else if matches!(t, "file" | "document" | "input_file")
                        && !mm_types.contains(&"document")
                    {
                        mm_types.push("document");
                    }
                }
            }
        }
    }

    RoutingMetadata {
        estimated_prompt_tokens: req.estimate_prompt_tokens(),
        turn_count: req.messages.len(),
        tool_count,
        has_response_format_schema,
        multimodal_types: mm_types,
        requested_model: &req.model,
    }
}

/// Applies smart head+tail truncation ONLY when a prompt exceeds `MAX_ROUTING_MSG_CHARS`
/// so 100k-token prompts transfer compactly to `loom_brain` in <2 ms while keeping zero-clone
/// borrowing for normal-sized prompts (LOOM-ML-008, LOOM-RUST-009).
fn compact_messages_for_routing<'a>(messages: &'a [ChatMessage]) -> Cow<'a, [ChatMessage]> {
    let needs_trunc = messages.iter().any(|m| match &m.content {
        Value::String(s) => s.len() > MAX_ROUTING_MSG_CHARS,
        _ => false,
    });
    if !needs_trunc {
        return Cow::Borrowed(messages);
    }

    let compacted: Vec<ChatMessage> = messages
        .iter()
        .map(|m| {
            let content = match &m.content {
                Value::String(s) if s.len() > MAX_ROUTING_MSG_CHARS => {
                    let half = MAX_ROUTING_MSG_CHARS / 2;
                    let head: String = s.chars().take(half).collect();
                    let tail: String = s
                        .chars()
                        .rev()
                        .take(half)
                        .collect::<String>()
                        .chars()
                        .rev()
                        .collect();
                    Value::String(format!("{head}\n...[truncated]...\n{tail}"))
                }
                other => other.clone(),
            };
            ChatMessage {
                role: m.role.clone(),
                content,
                name: m.name.clone(),
                tool_call_id: m.tool_call_id.clone(),
                tool_calls: m.tool_calls.clone(),
                extra: m.extra.clone(),
            }
        })
        .collect();
    Cow::Owned(compacted)
}

impl RouterClient {
    pub fn new(
        http: reqwest::Client,
        brain_base_url: &str,
        timeout_ms: u64,
        safe_default_tier: String,
    ) -> Self {
        Self::new_with_internal_token(http, brain_base_url, timeout_ms, safe_default_tier, None)
    }

    pub fn new_with_internal_token(
        http: reqwest::Client,
        brain_base_url: &str,
        timeout_ms: u64,
        safe_default_tier: String,
        internal_auth_token: Option<String>,
    ) -> Self {
        let trimmed = brain_base_url.trim_end_matches('/');
        Self {
            http,
            decide_url: format!("{trimmed}/v1/decide"),
            feedback_url: format!("{trimmed}/v1/feedback"),
            research_stats_url: format!("{trimmed}/v1/research/stats"),
            timeout: Duration::from_millis(timeout_ms),
            safe_default_tier,
            internal_auth_token: internal_auth_token.filter(|s| !s.trim().is_empty()),
            feedback_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_FEEDBACK_TASKS)),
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

    /// Non-blocking fire-and-forget feedback emission to `loom_brain /v1/feedback` (`LOOM-V4-002`).
    ///
    /// Bounded to `MAX_CONCURRENT_FEEDBACK_TASKS` in-flight tasks and adds zero latency to the
    /// client hot path. Silently sheds feedback if `loom_brain` is saturated or unreachable.
    pub fn emit_feedback(&self, payload: FeedbackPayload) {
        if payload.prompt.trim().is_empty() {
            return;
        }
        let Ok(permit) = self.feedback_permits.clone().try_acquire_owned() else {
            return;
        };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let http = self.http.clone();
        let url = self.feedback_url.clone();
        let token = self.internal_auth_token.clone();
        let mut bounded_payload = payload;
        if bounded_payload.prompt.len() > 2048 {
            bounded_payload.prompt = bounded_payload.prompt.chars().take(2048).collect();
        }
        handle.spawn(async move {
            let _permit = permit;
            let mut rb = http
                .post(&url)
                .timeout(Duration::from_millis(500))
                .json(&bounded_payload);
            if let Some(ref tok) = token {
                rb = rb.header("x-loom-internal-token", tok);
            }
            let _ = rb.send().await;
        });
    }

    /// Fetches live online research controller stats (`GET /v1/research/stats`) from `loom_brain`.
    pub async fn fetch_research_stats(&self) -> Option<Value> {
        let mut rb = self
            .http
            .get(&self.research_stats_url)
            .timeout(Duration::from_millis(1500));
        if let Some(ref tok) = self.internal_auth_token {
            rb = rb.header("x-loom-internal-token", tok);
        }
        let resp = rb.send().await.ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json::<Value>().await.ok()
    }

    /// Calls `loom_brain /v1/decide` with structural metadata, smart head+tail compaction for huge prompts,
    /// deadline propagation, optional internal service auth, and cancellation support (LOOM-RUST-009, LOOM-REL-003, LOOM-SEC-012).
    pub async fn decide(
        &self,
        req: &ChatCompletionRequest,
        request_id: &str,
        session_id: Option<&str>,
        force_low_confidence: bool,
        remaining_budget: Duration,
        cancel_token: &CancellationToken,
    ) -> Result<BrainDecideResponse, DecideCancelled> {
        let compact = compact_messages_for_routing(&req.messages);
        let payload = BorrowedBrainDecideRequest {
            messages: compact.as_ref(),
            has_multimodal: req.has_multimodal(),
            request_id,
            session_id,
            force_low_confidence,
            metadata: extract_routing_metadata(req),
        };
        let effective_timeout = self
            .timeout
            .min(remaining_budget.max(Duration::from_millis(1)));

        let mut req_builder = self
            .http
            .post(&self.decide_url)
            .header("x-request-id", request_id)
            .timeout(effective_timeout)
            .json(&payload);
        if let Some(ref tok) = self.internal_auth_token {
            req_builder = req_builder.header("x-loom-internal-token", tok);
        }
        let fut = req_builder.send();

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
