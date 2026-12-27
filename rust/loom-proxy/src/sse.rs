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
}
