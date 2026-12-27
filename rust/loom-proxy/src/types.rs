use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default)]
    pub content: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Value>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatCompletionRequest {
    #[serde(default = "default_model")]
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(default)]
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

fn default_model() -> String {
    "auto".to_string()
}

/// Zero-clone borrowed upstream serialization view (LOOM-RUST-009).
/// Eliminates cloning `req.messages` and `req.extra` on every failover hop.
#[derive(Serialize)]
pub struct BorrowedUpstreamRequest<'a> {
    pub model: &'a str,
    pub messages: &'a [ChatMessage],
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<Value>,
    #[serde(flatten)]
    pub extra: &'a serde_json::Map<String, Value>,
}

impl ChatCompletionRequest {
    pub fn as_upstream_view<'a>(&'a self, model_override: &'a str) -> BorrowedUpstreamRequest<'a> {
        let inject_stream_opts = self.stream && !self.extra.contains_key("stream_options");
        BorrowedUpstreamRequest {
            model: model_override,
            messages: &self.messages,
            stream: self.stream,
            max_tokens: self.max_tokens,
            max_completion_tokens: self.max_completion_tokens,
            temperature: self.temperature,
            top_p: self.top_p,
            seed: self.seed,
            n: self.n,
            stream_options: if inject_stream_opts {
                Some(serde_json::json!({"include_usage": true}))
            } else {
                None
            },
            extra: &self.extra,
        }
    }

    /// Returns true if sampling is explicitly stochastic (`temperature > 0.0` without a fixed `seed`).
    pub fn is_explicitly_stochastic(&self) -> bool {
        self.temperature.is_some_and(|t| t > 0.0) && self.seed.is_none()
    }

    /// Detects multimodal content parts (`image_url`, `input_audio`, `file`, or PDF data URIs).
    pub fn has_multimodal(&self) -> bool {
        for msg in &self.messages {
            if let Value::Array(parts) = &msg.content {
                for part in parts {
                    if let Some(obj) = part.as_object() {
                        if let Some(t) = obj.get("type").and_then(|v| v.as_str()) {
                            if matches!(
                                t,
                                "image_url"
                                    | "image"
                                    | "input_image"
                                    | "input_audio"
                                    | "audio"
                                    | "file"
                                    | "document"
                                    | "input_file"
                                    | "video_url"
                                    | "video"
                            ) {
                                return true;
                            }
                        }
                        if obj.contains_key("image_url")
                            || obj.contains_key("input_audio")
                            || obj.contains_key("file")
                        {
                            return true;
                        }
                    }
                }
            } else if let Value::String(s) = &msg.content {
                if s.contains("data:image/")
                    || s.contains("data:application/pdf")
                    || s.contains("data:audio/")
                {
                    return true;
                }
            }
        }
        false
    }

    /// Calibrated zero-download BPE/subword pre-flight token estimate (LOOM-COST-004).
    pub fn estimate_prompt_tokens(&self) -> u64 {
        let mut tokens: u64 = 0;
        for m in &self.messages {
            // ~4 tokens per chat message role/envelope overhead
            tokens += 4;
            tokens += match &m.content {
                Value::String(s) => crate::tokenizer::estimate_bpe_tokens(s),
                Value::Null => 0,
                v => crate::tokenizer::estimate_bpe_tokens(&v.to_string()),
            };
            if let Some(tc) = &m.tool_calls {
                tokens += crate::tokenizer::estimate_bpe_tokens(&tc.to_string());
            }
            if !m.extra.is_empty() {
                tokens += crate::tokenizer::estimate_bpe_tokens(
                    &Value::Object(m.extra.clone()).to_string(),
                );
            }
        }
        if let Some(tools) = self.extra.get("tools") {
            tokens += crate::tokenizer::estimate_bpe_tokens(&tools.to_string());
        }
        tokens.max(8)
    }
}

/// Structured request metadata sent to `loom_brain` for structural routing features (LOOM-ML-008).
#[derive(Debug, Clone, Serialize)]
pub struct RoutingMetadata<'a> {
    pub estimated_prompt_tokens: u64,
    pub turn_count: usize,
    pub tool_count: usize,
    pub has_response_format_schema: bool,
    pub multimodal_types: Vec<&'static str>,
    pub requested_model: &'a str,
}

/// Zero-clone borrowed control-plane decision request (LOOM-RUST-009, LOOM-ML-008).
#[derive(Serialize)]
pub struct BorrowedBrainDecideRequest<'a> {
    pub messages: &'a [ChatMessage],
    pub has_multimodal: bool,
    pub request_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<&'a str>,
    pub force_low_confidence: bool,
    pub metadata: RoutingMetadata<'a>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct BrainDecideResponse {
    pub tier: String,
    pub decision_source: String,
    pub confidence: f64,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default)]
    pub injection_probability: f64,
    #[serde(default)]
    pub latency_ms: f64,
    #[serde(default)]
    pub escalated: bool,
    #[serde(default)]
    pub escalation_reason: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CachedPayload {
    pub tier: String,
    pub is_stream: bool,
    /// Raw JSON body when `is_stream == false`.
    pub json_body: Option<String>,
    /// Collected validated SSE frames when `is_stream == true`.
    pub sse_chunks: Option<Vec<String>>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_chat_message_preserves_tool_calls_and_null_content() {
        let raw = json!({
            "model": "auto",
            "messages": [
                {"role": "user", "content": "What is the weather in Tokyo?"},
                {
                    "role": "assistant",
                    "tool_calls": [{
                        "id": "call_123",
                        "type": "function",
                        "function": {"name": "get_weather", "arguments": "{\"city\":\"Tokyo\"}"}
                    }]
                },
                {
                    "role": "tool",
                    "tool_call_id": "call_123",
                    "name": "get_weather",
                    "content": "{\"temp_c\": 21}"
                }
            ],
            "tools": [{"type": "function", "function": {"name": "get_weather"}}],
            "tool_choice": "auto"
        });
        let req: ChatCompletionRequest = serde_json::from_value(raw).unwrap();
        let view_val = serde_json::to_value(req.as_upstream_view("override-model")).unwrap();
        assert_eq!(view_val["model"], json!("override-model"));
        assert_eq!(
            view_val["messages"][1]["tool_calls"][0]["id"],
            json!("call_123")
        );
        assert_eq!(view_val["messages"][2]["tool_call_id"], json!("call_123"));
        assert_eq!(view_val["messages"][2]["name"], json!("get_weather"));
    }
}
