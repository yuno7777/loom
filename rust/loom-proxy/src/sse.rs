use serde_json::Value;

#[derive(Debug, Clone, Default)]
pub struct SseUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Incremental byte-level SSE framer that preserves multi-byte UTF-8 split across TCP chunks,
/// detects SSE error frames, validates `[DONE]` / `finish_reason`, and extracts actual `usage`
/// (LOOM-REL-001, LOOM-REL-002, LOOM-COST-001).
#[derive(Debug, Default)]
pub struct SseStreamValidator {
    pending: Vec<u8>,
    frames: Vec<String>,
    total_bytes: usize,
    saw_done: bool,
    saw_finish_reason: bool,
    saw_error: bool,
    saw_valid_event: bool,
    emitted_delta_chunks: u64,
    usage: Option<SseUsage>,
    max_cache_bytes: usize,
    exceeded_cache_limit: bool,
}

impl SseStreamValidator {
    pub fn new(max_cache_bytes: usize) -> Self {
        Self {
            max_cache_bytes,
            ..Self::default()
        }
    }

    pub fn push_chunk(&mut self, chunk: &[u8]) {
        self.total_bytes = self.total_bytes.saturating_add(chunk.len());
        if self.total_bytes > self.max_cache_bytes {
            self.exceeded_cache_limit = true;
            // Release buffered frames immediately once cache limit is exceeded to bound memory.
            self.frames.clear();
        }
        self.pending.extend_from_slice(chunk);
        self.drain_complete_events();
    }

    pub fn finish(&mut self) {
        if !self.pending.is_empty() {
            let tail = std::mem::take(&mut self.pending);
            self.process_event_bytes(&tail);
        }
    }

    fn drain_complete_events(&mut self) {
        while let Some((split_idx, delim_len)) = find_event_delimiter(&self.pending) {
            let event_end = split_idx + delim_len;
            let event_bytes: Vec<u8> = self.pending.drain(..event_end).collect();
            self.process_event_bytes(&event_bytes);
        }
    }

    fn process_event_bytes(&mut self, event_bytes: &[u8]) {
        let Ok(event_str) = std::str::from_utf8(event_bytes) else {
            // Malformed UTF-8 in a complete SSE frame -> mark unsafe for caching.
            self.saw_error = true;
            return;
        };

        if !self.exceeded_cache_limit {
            self.frames.push(event_str.to_string());
        }

        let mut data_lines = Vec::new();
        for raw_line in event_str.lines() {
            let line = raw_line.trim_end_matches('\r');
            if let Some(rest) = line.strip_prefix("event:") {
                if rest.trim().eq_ignore_ascii_case("error") {
                    self.saw_error = true;
                }
            } else if let Some(rest) = line.strip_prefix("data:") {
                data_lines.push(rest.trim_start());
            }
        }

        if data_lines.is_empty() {
            return;
        }

        let data = data_lines.join("\n");
        let trimmed = data.trim();
        if trimmed.is_empty() {
            return;
        }

        if trimmed == "[DONE]" {
            self.saw_done = true;
            self.saw_valid_event = true;
            return;
        }

        if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
            if val.get("error").is_some_and(|e| !e.is_null()) {
                self.saw_error = true;
                return;
            }
            self.saw_valid_event = true;

            if let Some(usage_obj) = val.get("usage").and_then(|u| u.as_object()) {
                let p = usage_obj
                    .get("prompt_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let c = usage_obj
                    .get("completion_tokens")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                if p > 0 || c > 0 {
                    self.usage = Some(SseUsage {
                        prompt_tokens: p,
                        completion_tokens: c,
                    });
                }
            }

            if let Some(choices) = val.get("choices").and_then(|c| c.as_array()) {
                for ch in choices {
                    if ch
                        .get("finish_reason")
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| !s.is_empty())
                    {
                        self.saw_finish_reason = true;
                    }
                    if let Some(delta) = ch.get("delta") {
                        let has_content = delta
                            .get("content")
                            .and_then(|v| v.as_str())
                            .is_some_and(|s| !s.is_empty());
                        let has_tools = delta.get("tool_calls").is_some_and(|v| !v.is_null());
                        if has_content || has_tools {
                            self.emitted_delta_chunks += 1;
                        }
                    }
                }
            }
        }
    }

    pub fn saw_error(&self) -> bool {
        self.saw_error
    }

    pub fn saw_valid_event(&self) -> bool {
        self.saw_valid_event
    }

    pub fn is_complete_and_cacheable(&self) -> bool {
        !self.saw_error
            && !self.exceeded_cache_limit
            && (self.saw_done || self.saw_finish_reason)
            && !self.frames.is_empty()
    }

    pub fn usage_or_estimate(&self, prompt_fallback: u64) -> (u64, u64) {
        if let Some(ref u) = self.usage {
            let p = if u.prompt_tokens > 0 {
                u.prompt_tokens
            } else {
                prompt_fallback
            };
            return (p, u.completion_tokens);
        }
        (prompt_fallback, self.emitted_delta_chunks)
    }

    pub fn into_frames(self) -> Vec<String> {
        self.frames
    }
}

fn find_event_delimiter(buf: &[u8]) -> Option<(usize, usize)> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == b'\n' && buf[i + 1] == b'\n' {
            return Some((i, 2));
        }
        if i + 3 < buf.len()
            && buf[i] == b'\r'
            && buf[i + 1] == b'\n'
            && buf[i + 2] == b'\r'
            && buf[i + 3] == b'\n'
        {
            return Some((i, 4));
        }
        i += 1;
    }
    None
}

/// Translates provider-native streaming frames (Anthropic SSE, Gemini/Vertex SSE,
/// AWS Bedrock ConverseStream binary event-stream) into canonical OpenAI SSE chunks
/// (`LOOM-V4-004`). Pass-through for OpenAI-compatible, Azure OpenAI, and Mock upstreams.
pub struct ProviderStreamTranslator {
    kind: crate::config::ProviderKind,
    model_id: String,
    stream_id: String,
    buf: Vec<u8>,
    prompt_tokens: u64,
    completion_tokens: u64,
    tool_index: usize,
    emitted_done: bool,
}

impl ProviderStreamTranslator {
    pub fn new(kind: crate::config::ProviderKind, model_id: String, stream_id: String) -> Self {
        Self {
            kind,
            model_id,
            stream_id,
            buf: Vec::new(),
            prompt_tokens: 0,
            completion_tokens: 0,
            tool_index: 0,
            emitted_done: false,
        }
    }

    pub fn is_passthrough(&self) -> bool {
        matches!(
            self.kind,
            crate::config::ProviderKind::Mock
                | crate::config::ProviderKind::OpenAICompat
                | crate::config::ProviderKind::AzureOpenAI
        )
    }

    /// Rewrites non-streaming provider URLs to their native streaming endpoints when `stream: true`.
    pub fn streaming_url(kind: crate::config::ProviderKind, url: &str) -> String {
        match kind {
            crate::config::ProviderKind::Gemini | crate::config::ProviderKind::VertexAI => {
                let mut u = url.replace(":generateContent", ":streamGenerateContent");
                if !u.contains("alt=sse") {
                    if u.contains('?') {
                        u.push_str("&alt=sse");
                    } else {
                        u.push_str("?alt=sse");
                    }
                }
                u
            }
            crate::config::ProviderKind::Bedrock => {
                if url.ends_with("/converse") {
                    format!("{url}-stream")
                } else {
                    url.replace("/converse?", "/converse-stream?")
                }
            }
            _ => url.to_string(),
        }
    }

    fn openai_chunk(
        &self,
        delta: Value,
        finish_reason: Option<&str>,
        usage: Option<Value>,
    ) -> bytes::Bytes {
        let mut obj = serde_json::json!({
            "id": self.stream_id,
            "object": "chat.completion.chunk",
            "model": self.model_id,
            "choices": [{
                "index": 0,
                "delta": delta,
                "finish_reason": finish_reason,
            }]
        });
        if let Some(u) = usage {
            obj["usage"] = u;
        }
        bytes::Bytes::from(format!("data: {obj}\n\n"))
    }

    fn openai_usage_chunk(&self) -> Option<bytes::Bytes> {
        if self.prompt_tokens == 0 && self.completion_tokens == 0 {
            return None;
        }
        let obj = serde_json::json!({
            "id": self.stream_id,
            "object": "chat.completion.chunk",
            "model": self.model_id,
            "choices": [],
            "usage": {
                "prompt_tokens": self.prompt_tokens,
                "completion_tokens": self.completion_tokens,
                "total_tokens": self.prompt_tokens + self.completion_tokens
            }
        });
        Some(bytes::Bytes::from(format!("data: {obj}\n\n")))
    }

    pub fn push_raw(&mut self, chunk: &[u8]) -> Vec<bytes::Bytes> {
        if self.is_passthrough() {
            return vec![bytes::Bytes::copy_from_slice(chunk)];
        }
        self.buf.extend_from_slice(chunk);
        match self.kind {
            crate::config::ProviderKind::Anthropic => self.drain_anthropic(),
            crate::config::ProviderKind::Gemini | crate::config::ProviderKind::VertexAI => {
                self.drain_gemini()
            }
            crate::config::ProviderKind::Bedrock => self.drain_bedrock_eventstream(),
            _ => vec![bytes::Bytes::copy_from_slice(chunk)],
        }
    }

    pub fn finish(&mut self) -> Vec<bytes::Bytes> {
        if self.is_passthrough() {
            return Vec::new();
        }
        let mut out = match self.kind {
            crate::config::ProviderKind::Anthropic => self.drain_anthropic(),
            crate::config::ProviderKind::Gemini | crate::config::ProviderKind::VertexAI => {
                self.drain_gemini()
            }
            crate::config::ProviderKind::Bedrock => self.drain_bedrock_eventstream(),
            _ => Vec::new(),
        };
        if !self.emitted_done {
            if let Some(u) = self.openai_usage_chunk() {
                out.push(u);
            }
            out.push(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
            self.emitted_done = true;
        }
        out
    }

    fn drain_anthropic(&mut self) -> Vec<bytes::Bytes> {
        let mut out = Vec::new();
        while let Some((split_idx, delim_len)) = find_event_delimiter(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..split_idx + delim_len).collect();
            let Ok(text) = std::str::from_utf8(&raw) else {
                continue;
            };
            let mut event_name = String::new();
            let mut data_lines = Vec::new();
            for line in text.lines() {
                let line = line.trim_end_matches('\r');
                if let Some(ev) = line.strip_prefix("event:") {
                    event_name = ev.trim().to_string();
                } else if let Some(d) = line.strip_prefix("data:") {
                    data_lines.push(d.trim_start());
                }
            }
            let payload_str = data_lines.join("\n");
            let Ok(v) = serde_json::from_str::<Value>(payload_str.trim()) else {
                continue;
            };
            let ev = if event_name.is_empty() {
                v.get("type")
                    .and_then(|t| t.as_str())
                    .unwrap_or("")
                    .to_string()
            } else {
                event_name
            };
            match ev.as_str() {
                "message_start" => {
                    if let Some(inp) = v
                        .pointer("/message/usage/input_tokens")
                        .and_then(|x| x.as_u64())
                    {
                        self.prompt_tokens = inp;
                    }
                    out.push(self.openai_chunk(
                        serde_json::json!({"role": "assistant"}),
                        None,
                        None,
                    ));
                }
                "content_block_start" => {
                    if let Some(cb) = v.get("content_block") {
                        if cb.get("type").and_then(|t| t.as_str()) == Some("tool_use") {
                            let idx = self.tool_index;
                            self.tool_index += 1;
                            let id = cb.get("id").and_then(|x| x.as_str()).unwrap_or("call_0");
                            let name = cb.get("name").and_then(|x| x.as_str()).unwrap_or("");
                            out.push(self.openai_chunk(
                                serde_json::json!({
                                    "tool_calls": [{
                                        "index": idx,
                                        "id": id,
                                        "type": "function",
                                        "function": {"name": name, "arguments": ""}
                                    }]
                                }),
                                None,
                                None,
                            ));
                        }
                    }
                }
                "content_block_delta" => {
                    if let Some(delta) = v.get("delta") {
                        match delta.get("type").and_then(|t| t.as_str()) {
                            Some("text_delta") => {
                                if let Some(txt) = delta.get("text").and_then(|x| x.as_str()) {
                                    out.push(self.openai_chunk(
                                        serde_json::json!({"content": txt}),
                                        None,
                                        None,
                                    ));
                                }
                            }
                            Some("input_json_delta") => {
                                if let Some(pj) = delta.get("partial_json").and_then(|x| x.as_str())
                                {
                                    let idx = self.tool_index.saturating_sub(1);
                                    out.push(self.openai_chunk(
                                        serde_json::json!({
                                            "tool_calls": [{
                                                "index": idx,
                                                "function": {"arguments": pj}
                                            }]
                                        }),
                                        None,
                                        None,
                                    ));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "message_delta" => {
                    if let Some(out_tok) =
                        v.pointer("/usage/output_tokens").and_then(|x| x.as_u64())
                    {
                        self.completion_tokens = out_tok;
                    }
                    let fr = match v.pointer("/delta/stop_reason").and_then(|x| x.as_str()) {
                        Some("tool_use") => "tool_calls",
                        Some("max_tokens") => "length",
                        _ => "stop",
                    };
                    out.push(self.openai_chunk(serde_json::json!({}), Some(fr), None));
                }
                "message_stop" => {
                    if let Some(u) = self.openai_usage_chunk() {
                        out.push(u);
                    }
                    out.push(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                    self.emitted_done = true;
                }
                "error" => {
                    out.push(bytes::Bytes::from(format!("data: {v}\n\n")));
                }
                _ => {}
            }
        }
        out
    }

    fn drain_gemini(&mut self) -> Vec<bytes::Bytes> {
        let mut out = Vec::new();
        while let Some((split_idx, delim_len)) = find_event_delimiter(&self.buf) {
            let raw: Vec<u8> = self.buf.drain(..split_idx + delim_len).collect();
            let Ok(text) = std::str::from_utf8(&raw) else {
                continue;
            };
            let mut data_lines = Vec::new();
            for line in text.lines() {
                if let Some(d) = line.trim_end_matches('\r').strip_prefix("data:") {
                    data_lines.push(d.trim_start());
                }
            }
            let payload_str = data_lines.join("\n");
            let trimmed = payload_str.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
                continue;
            };
            if v.get("error").is_some_and(|e| !e.is_null()) {
                out.push(bytes::Bytes::from(format!("data: {v}\n\n")));
                continue;
            }
            if let Some(um) = v.get("usageMetadata") {
                if let Some(p) = um.get("promptTokenCount").and_then(|x| x.as_u64()) {
                    self.prompt_tokens = p;
                }
                if let Some(c) = um.get("candidatesTokenCount").and_then(|x| x.as_u64()) {
                    self.completion_tokens = c;
                }
            }
            if let Some(cand) = v.pointer("/candidates/0") {
                if let Some(parts) = cand.pointer("/content/parts").and_then(|p| p.as_array()) {
                    for part in parts {
                        if let Some(txt) = part.get("text").and_then(|x| x.as_str()) {
                            out.push(self.openai_chunk(
                                serde_json::json!({"content": txt}),
                                None,
                                None,
                            ));
                        } else if let Some(fc) = part.get("functionCall") {
                            let idx = self.tool_index;
                            self.tool_index += 1;
                            let name = fc.get("name").and_then(|x| x.as_str()).unwrap_or("");
                            let args = serde_json::to_string(
                                fc.get("args").unwrap_or(&serde_json::json!({})),
                            )
                            .unwrap_or_else(|_| "{}".to_string());
                            out.push(self.openai_chunk(
                                serde_json::json!({
                                    "tool_calls": [{
                                        "index": idx,
                                        "id": format!("call_gem_{idx}"),
                                        "type": "function",
                                        "function": {"name": name, "arguments": args}
                                    }]
                                }),
                                None,
                                None,
                            ));
                        }
                    }
                }
                if let Some(fr_raw) = cand.get("finishReason").and_then(|x| x.as_str()) {
                    if !fr_raw.is_empty() {
                        let fr = match fr_raw {
                            "MAX_TOKENS" => "length",
                            "SAFETY" => "content_filter",
                            _ => "stop",
                        };
                        out.push(self.openai_chunk(serde_json::json!({}), Some(fr), None));
                    }
                }
            }
        }
        out
    }

    fn drain_bedrock_eventstream(&mut self) -> Vec<bytes::Bytes> {
        let mut out = Vec::new();
        // AWS EventStream framing: [4B total_len][4B headers_len][4B prelude_crc][headers][payload][4B msg_crc]
        while self.buf.len() >= 12 {
            let total_len =
                u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
            let headers_len =
                u32::from_be_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]) as usize;
            if total_len < 16 || 12 + headers_len + 4 > total_len {
                // Corrupt binary header -> surface as SSE error so validator triggers failover
                self.buf.clear();
                out.push(bytes::Bytes::from_static(
                    b"data: {\"error\":{\"message\":\"malformed bedrock eventstream frame\"}}\n\n",
                ));
                break;
            }
            if self.buf.len() < total_len {
                break;
            }
            let frame: Vec<u8> = self.buf.drain(..total_len).collect();
            let headers_bytes = &frame[12..12 + headers_len];
            let payload_bytes = &frame[12 + headers_len..total_len - 4];

            let (event_type, message_type) = parse_aws_eventstream_headers(headers_bytes);
            if message_type.as_deref() == Some("exception") {
                let msg = String::from_utf8_lossy(payload_bytes);
                out.push(bytes::Bytes::from(format!(
                    "data: {}\n\n",
                    serde_json::json!({"error": {"message": msg.to_string(), "type": event_type.unwrap_or_else(|| "bedrock_exception".into())}})
                )));
                continue;
            }

            let Ok(v) = serde_json::from_slice::<Value>(payload_bytes) else {
                continue;
            };
            match event_type.as_deref() {
                Some("messageStart") => {
                    out.push(self.openai_chunk(
                        serde_json::json!({"role": "assistant"}),
                        None,
                        None,
                    ));
                }
                Some("contentBlockStart") => {
                    if let Some(tu) = v.pointer("/start/toolUse") {
                        let idx = self.tool_index;
                        self.tool_index += 1;
                        let id = tu
                            .get("toolUseId")
                            .and_then(|x| x.as_str())
                            .unwrap_or("call_0");
                        let name = tu.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        out.push(self.openai_chunk(
                            serde_json::json!({
                                "tool_calls": [{
                                    "index": idx,
                                    "id": id,
                                    "type": "function",
                                    "function": {"name": name, "arguments": ""}
                                }]
                            }),
                            None,
                            None,
                        ));
                    }
                }
                Some("contentBlockDelta") => {
                    if let Some(txt) = v.pointer("/delta/text").and_then(|x| x.as_str()) {
                        out.push(self.openai_chunk(
                            serde_json::json!({"content": txt}),
                            None,
                            None,
                        ));
                    } else if let Some(inp) =
                        v.pointer("/delta/toolUse/input").and_then(|x| x.as_str())
                    {
                        let idx = self.tool_index.saturating_sub(1);
                        out.push(self.openai_chunk(
                            serde_json::json!({
                                "tool_calls": [{
                                    "index": idx,
                                    "function": {"arguments": inp}
                                }]
                            }),
                            None,
                            None,
                        ));
                    }
                }
                Some("messageStop") => {
                    let fr = match v.get("stopReason").and_then(|x| x.as_str()) {
                        Some("tool_use") => "tool_calls",
                        Some("max_tokens") => "length",
                        _ => "stop",
                    };
                    out.push(self.openai_chunk(serde_json::json!({}), Some(fr), None));
                }
                Some("metadata") => {
                    if let Some(inp) = v.pointer("/usage/inputTokens").and_then(|x| x.as_u64()) {
                        self.prompt_tokens = inp;
                    }
                    if let Some(out_t) = v.pointer("/usage/outputTokens").and_then(|x| x.as_u64()) {
                        self.completion_tokens = out_t;
                    }
                    if let Some(u) = self.openai_usage_chunk() {
                        out.push(u);
                    }
                    out.push(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                    self.emitted_done = true;
                }
                _ => {}
            }
        }
        out
    }
}

fn parse_aws_eventstream_headers(mut data: &[u8]) -> (Option<String>, Option<String>) {
    let mut event_type = None;
    let mut message_type = None;
    while !data.is_empty() {
        let name_len = data[0] as usize;
        if data.len() < 1 + name_len + 1 {
            break;
        }
        let name = String::from_utf8_lossy(&data[1..1 + name_len]).to_string();
        let val_type = data[1 + name_len];
        data = &data[2 + name_len..];
        match val_type {
            0 | 1 => {}
            2 => {
                if data.is_empty() {
                    break;
                }
                data = &data[1..];
            }
            3 => {
                if data.len() < 2 {
                    break;
                }
                data = &data[2..];
            }
            4 => {
                if data.len() < 4 {
                    break;
                }
                data = &data[4..];
            }
            5 | 8 => {
                if data.len() < 8 {
                    break;
                }
                data = &data[8..];
            }
            6 | 7 => {
                if data.len() < 2 {
                    break;
                }
                let vlen = u16::from_be_bytes([data[0], data[1]]) as usize;
                if data.len() < 2 + vlen {
                    break;
                }
                if val_type == 7 {
                    let val = String::from_utf8_lossy(&data[2..2 + vlen]).to_string();
                    if name == ":event-type" {
                        event_type = Some(val);
                    } else if name == ":message-type" {
                        message_type = Some(val);
                    }
                }
                data = &data[2 + vlen..];
            }
            9 => {
                if data.len() < 16 {
                    break;
                }
                data = &data[16..];
            }
            _ => break,
        }
    }
    (event_type, message_type)
}

/// Encodes an AWS binary EventStream message frame (used in tests and contract fixtures).
pub fn encode_aws_eventstream_frame(event_type: &str, payload: &[u8]) -> Vec<u8> {
    let mut headers = Vec::new();
    for (k, v) in [(":event-type", event_type), (":message-type", "event")] {
        headers.push(k.len() as u8);
        headers.extend_from_slice(k.as_bytes());
        headers.push(7u8); // string
        headers.extend_from_slice(&(v.len() as u16).to_be_bytes());
        headers.extend_from_slice(v.as_bytes());
    }
    let headers_len = headers.len() as u32;
    let total_len = (12 + headers.len() + payload.len() + 4) as u32;
    let mut frame = Vec::with_capacity(total_len as usize);
    frame.extend_from_slice(&total_len.to_be_bytes());
    frame.extend_from_slice(&headers_len.to_be_bytes());
    frame.extend_from_slice(&0u32.to_be_bytes()); // prelude crc placeholder
    frame.extend_from_slice(&headers);
    frame.extend_from_slice(payload);
    frame.extend_from_slice(&0u32.to_be_bytes()); // msg crc placeholder
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_multibyte_utf8_preserved_byte_identically() {
        let full = "data: {\"choices\":[{\"delta\":{\"content\":\"🚀日本語\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let raw = full.as_bytes();
        // Split right in the middle of the 4-byte emoji '🚀'
        let split_pos = raw.iter().position(|&b| b == 0xF0).unwrap() + 2;

        let mut v = SseStreamValidator::new(1024 * 1024);
        v.push_chunk(&raw[..split_pos]);
        v.push_chunk(&raw[split_pos..]);
        v.finish();

        assert!(v.is_complete_and_cacheable());
        assert!(!v.saw_error());
        let joined: String = v.into_frames().concat();
        assert_eq!(joined, full);
    }

    #[test]
    fn test_truncated_stream_without_done_or_finish_is_not_cacheable() {
        let partial =
            "data: {\"choices\":[{\"delta\":{\"content\":\"half\"},\"finish_reason\":null}]}\n\n";
        let mut v = SseStreamValidator::new(1024 * 1024);
        v.push_chunk(partial.as_bytes());
        v.finish();
        assert!(!v.is_complete_and_cacheable());
    }

    #[test]
    fn test_sse_error_and_usage_extraction() {
        let mut v_err = SseStreamValidator::new(1024 * 1024);
        v_err.push_chunk(b"data: {\"error\":{\"message\":\"overloaded\"}}\n\n");
        assert!(v_err.saw_error());
        assert!(!v_err.is_complete_and_cacheable());

        let mut v_ok = SseStreamValidator::new(1024 * 1024);
        v_ok.push_chunk(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
        );
        v_ok.push_chunk(
            b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":42,\"completion_tokens\":7}}\n\n",
        );
        v_ok.push_chunk(b"data: [DONE]\n\n");
        v_ok.finish();
        assert!(v_ok.is_complete_and_cacheable());
        assert_eq!(v_ok.usage_or_estimate(10), (42, 7));
    }

    #[test]
    fn test_anthropic_gemini_and_bedrock_stream_translators() {
        // 1. Anthropic SSE -> OpenAI SSE
        let mut anth = ProviderStreamTranslator::new(
            crate::config::ProviderKind::Anthropic,
            "claude-3-5-sonnet".into(),
            "chatcmpl-a".into(),
        );
        let raw_anth = concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"usage\":{\"input_tokens\":14}}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello \"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"Claude!\"}}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":6}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
        );
        let mut v_anth = SseStreamValidator::new(65536);
        for b in anth.push_raw(raw_anth.as_bytes()) {
            v_anth.push_chunk(&b);
        }
        v_anth.finish();
        assert!(v_anth.is_complete_and_cacheable());
        assert_eq!(v_anth.usage_or_estimate(1), (14, 6));

        // 2. Gemini SSE -> OpenAI SSE
        let mut gem = ProviderStreamTranslator::new(
            crate::config::ProviderKind::Gemini,
            "gemini-2.5-flash".into(),
            "chatcmpl-g".into(),
        );
        let raw_gem = concat!(
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi Gemini\"}]}}]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"!\"}]},\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":9,\"candidatesTokenCount\":5}}\n\n"
        );
        let mut v_gem = SseStreamValidator::new(65536);
        for b in gem.push_raw(raw_gem.as_bytes()) {
            v_gem.push_chunk(&b);
        }
        for b in gem.finish() {
            v_gem.push_chunk(&b);
        }
        v_gem.finish();
        assert!(v_gem.is_complete_and_cacheable());
        assert_eq!(v_gem.usage_or_estimate(1), (9, 5));

        // 3. AWS Bedrock ConverseStream binary EventStream -> OpenAI SSE (split across arbitrary byte boundary!)
        let mut br = ProviderStreamTranslator::new(
            crate::config::ProviderKind::Bedrock,
            "anthropic.claude-3-5-haiku".into(),
            "chatcmpl-b".into(),
        );
        let mut wire = Vec::new();
        wire.extend(encode_aws_eventstream_frame(
            "messageStart",
            br#"{"role":"assistant"}"#,
        ));
        wire.extend(encode_aws_eventstream_frame(
            "contentBlockDelta",
            br#"{"delta":{"text":"Bedrock stream"}}"#,
        ));
        wire.extend(encode_aws_eventstream_frame(
            "messageStop",
            br#"{"stopReason":"end_turn"}"#,
        ));
        wire.extend(encode_aws_eventstream_frame(
            "metadata",
            br#"{"usage":{"inputTokens":20,"outputTokens":8}}"#,
        ));
        let mut v_br = SseStreamValidator::new(65536);
        let mid = wire.len() / 2;
        for b in br.push_raw(&wire[..mid]) {
            v_br.push_chunk(&b);
        }
        for b in br.push_raw(&wire[mid..]) {
            v_br.push_chunk(&b);
        }
        for b in br.finish() {
            v_br.push_chunk(&b);
        }
        v_br.finish();
        assert!(v_br.is_complete_and_cacheable());
        assert_eq!(v_br.usage_or_estimate(1), (20, 8));
    }
}
