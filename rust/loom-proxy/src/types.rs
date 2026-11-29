use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: Value,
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
    pub temperature: Option<f32>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, Value>,
}

fn default_model() -> String {
    "auto".to_string()
}

impl ChatCompletionRequest {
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
                                    | "input_audio"
                                    | "audio"
                                    | "file"
                                    | "document"
                            ) {
                                return true;
                            }
                        }
                        if obj.contains_key("image_url") || obj.contains_key("input_audio") {
                            return true;
                        }
                    }
                }
            } else if let Value::String(s) = &msg.content {
                if s.contains("data:image/") || s.contains("data:application/pdf") {
                    return true;
                }
            }
        }
        false
    }

    /// Rough token estimate when upstream usage is unavailable.
    pub fn estimate_prompt_tokens(&self) -> u64 {
        let chars: usize = self
            .messages
            .iter()
            .map(|m| match &m.content {
                Value::String(s) => s.len(),
                v => v.to_string().len(),
            })
            .sum();
        ((chars / 4).max(8)) as u64
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BrainDecideRequest {
    pub messages: Vec<ChatMessage>,
    pub has_multimodal: bool,
    pub request_id: String,
    pub force_low_confidence: bool,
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
    /// Collected SSE frames when `is_stream == true`.
    pub sse_chunks: Option<Vec<String>>,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}
