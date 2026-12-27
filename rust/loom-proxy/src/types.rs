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

impl ChatCompletionRequest {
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

    /// Rough token estimate when upstream usage is unavailable.
    pub fn estimate_prompt_tokens(&self) -> u64 {
        let mut chars: usize = 0;
        for m in &self.messages {
            chars += match &m.content {
                Value::String(s) => s.len(),
                Value::Null => 0,
                v => v.to_string().len(),
            };
            if let Some(tc) = &m.tool_calls {
                chars += tc.to_string().len();
            }
            if !m.extra.is_empty() {
                chars += Value::Object(m.extra.clone()).to_string().len();
            }
        }
        if let Some(tools) = self.extra.get("tools") {
            chars += tools.to_string().len();
        }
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
        assert_eq!(req.messages.len(), 3);
        assert!(req.messages[1].content.is_null());
        assert!(req.messages[1].tool_calls.is_some());
        assert_eq!(req.messages[2].tool_call_id.as_deref(), Some("call_123"));
        assert_eq!(req.messages[2].name.as_deref(), Some("get_weather"));

        let roundtrip = serde_json::to_value(&req).unwrap();
        assert_eq!(
            roundtrip["messages"][1]["tool_calls"][0]["id"],
            json!("call_123")
        );
        assert_eq!(roundtrip["messages"][2]["tool_call_id"], json!("call_123"));
        assert_eq!(roundtrip["messages"][2]["name"], json!("get_weather"));
    }
}
