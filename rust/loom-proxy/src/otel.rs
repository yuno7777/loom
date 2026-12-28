//! Lightweight native OTLP/HTTP JSON distributed tracing exporter (`LOOM-V4-005`).
//!
//! Exports OpenTelemetry GenAI Semantic Convention spans (`gen_ai.system`, `gen_ai.request.model`,
//! `gen_ai.usage.input_tokens`, `gen_ai.usage.output_tokens`, `loom.routing.tier`, `loom.cache.status`,
//! `loom.cost.actual_usd`) to any OTLP/HTTP collector (`LOOM_OTLP_ENDPOINT`, e.g. Jaeger, Tempo,
//! Grafana Cloud, Honeycomb) without pulling heavy gRPC/protobuf runtime dependencies.

use serde_json::{json, Value};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

const OTLP_CHANNEL_CAP: usize = 512;
const OTLP_BATCH_SIZE: usize = 32;

#[derive(Debug, Clone)]
pub struct GenAiSpan {
    pub traceparent: String,
    pub name: String,
    pub start_unix_nanos: u64,
    pub end_unix_nanos: u64,
    pub provider: String,
    pub model: String,
    pub tier: String,
    pub decision_source: String,
    pub cache_status: String,
    pub tenant_id: String,
    pub status_code: u16,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub actual_cost_usd: f64,
    pub net_saved_usd: f64,
}

impl GenAiSpan {
    pub fn now_unix_nanos() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0)
    }

    /// Parses W3C `traceparent` (`00-<32hex trace_id>-<16hex span_id>-01`) cleanly.
    pub fn parse_traceparent(tp: &str) -> (String, String) {
        let parts: Vec<&str> = tp.split('-').collect();
        if parts.len() >= 3 && parts[1].len() == 32 && parts[2].len() == 16 {
            return (parts[1].to_string(), parts[2].to_string());
        }
        let tid = uuid::Uuid::new_v4().simple().to_string();
        let sid = tid[..16].to_string();
        (tid, sid)
    }

    pub fn to_otlp_span_json(&self) -> Value {
        let (trace_id, span_id) = Self::parse_traceparent(&self.traceparent);
        let status_code = if self.status_code >= 500 { 2 } else { 1 };
        json!({
            "traceId": trace_id,
            "spanId": span_id,
            "name": self.name,
            "kind": 2,
            "startTimeUnixNano": self.start_unix_nanos.to_string(),
            "endTimeUnixNano": self.end_unix_nanos.to_string(),
            "status": { "code": status_code },
            "attributes": [
                { "key": "gen_ai.system", "value": { "stringValue": self.provider } },
                { "key": "gen_ai.request.model", "value": { "stringValue": self.model } },
                { "key": "gen_ai.usage.input_tokens", "value": { "intValue": self.prompt_tokens.to_string() } },
                { "key": "gen_ai.usage.output_tokens", "value": { "intValue": self.completion_tokens.to_string() } },
                { "key": "loom.routing.tier", "value": { "stringValue": self.tier } },
                { "key": "loom.routing.source", "value": { "stringValue": self.decision_source } },
                { "key": "loom.cache.status", "value": { "stringValue": self.cache_status } },
                { "key": "loom.tenant.id", "value": { "stringValue": self.tenant_id } },
                { "key": "http.response.status_code", "value": { "intValue": self.status_code.to_string() } },
                { "key": "loom.cost.actual_usd", "value": { "doubleValue": self.actual_cost_usd } },
                { "key": "loom.cost.net_saved_usd", "value": { "doubleValue": self.net_saved_usd } }
            ]
        })
    }
}

pub fn build_otlp_export_payload(service_name: &str, spans: &[GenAiSpan]) -> Value {
    let otlp_spans: Vec<Value> = spans.iter().map(GenAiSpan::to_otlp_span_json).collect();
    json!({
        "resourceSpans": [{
            "resource": {
                "attributes": [
                    { "key": "service.name", "value": { "stringValue": service_name } },
                    { "key": "service.version", "value": { "stringValue": env!("CARGO_PKG_VERSION") } }
                ]
            },
            "scopeSpans": [{
                "scope": { "name": "loom.gateway.otel", "version": env!("CARGO_PKG_VERSION") },
                "spans": otlp_spans
            }]
        }]
    })
}

#[derive(Clone, Default)]
pub struct OtelSpanExporter {
    tx: Option<mpsc::Sender<GenAiSpan>>,
}

impl OtelSpanExporter {
    pub fn disabled() -> Self {
        Self { tx: None }
    }

    pub fn from_env(http: reqwest::Client) -> Self {
        let endpoint = std::env::var("LOOM_OTLP_ENDPOINT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match endpoint {
            Some(ep) => Self::with_endpoint(http, ep),
            None => Self::disabled(),
        }
    }

    pub fn with_endpoint(http: reqwest::Client, endpoint: String) -> Self {
        let url = if endpoint.ends_with("/v1/traces") {
            endpoint
        } else {
            format!("{}/v1/traces", endpoint.trim_end_matches('/'))
        };
        let (tx, mut rx) = mpsc::channel::<GenAiSpan>(OTLP_CHANNEL_CAP);
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let mut batch: Vec<GenAiSpan> = Vec::with_capacity(OTLP_BATCH_SIZE);
                let mut flush_tick = tokio::time::interval(Duration::from_millis(200));
                loop {
                    tokio::select! {
                        maybe_span = rx.recv() => {
                            match maybe_span {
                                Some(span) => {
                                    batch.push(span);
                                    if batch.len() >= OTLP_BATCH_SIZE {
                                        flush_batch(&http, &url, &mut batch).await;
                                    }
                                }
                                None => {
                                    if !batch.is_empty() {
                                        flush_batch(&http, &url, &mut batch).await;
                                    }
                                    break;
                                }
                            }
                        }
                        _ = flush_tick.tick() => {
                            if !batch.is_empty() {
                                flush_batch(&http, &url, &mut batch).await;
                            }
                        }
                    }
                }
            });
            Self { tx: Some(tx) }
        } else {
            Self::disabled()
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.tx.is_some()
    }

    /// Non-blocking span enqueue (`try_send`); drops cleanly if OTLP collector lags.
    pub fn record(&self, span: GenAiSpan) {
        if let Some(ref tx) = self.tx {
            let _ = tx.try_send(span);
        }
    }
}

async fn flush_batch(http: &reqwest::Client, url: &str, batch: &mut Vec<GenAiSpan>) {
    let payload = build_otlp_export_payload("loom-proxy", batch);
    batch.clear();
    let _ = http
        .post(url)
        .timeout(Duration::from_secs(2))
        .header("content-type", "application/json")
        .json(&payload)
        .send()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_otlp_genai_span_serialization_and_traceparent_parse() {
        let span = GenAiSpan {
            traceparent: "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01".into(),
            name: "chat.completions".into(),
            start_unix_nanos: 1_700_000_000_000_000_000,
            end_unix_nanos: 1_700_000_000_050_000_000,
            provider: "anthropic".into(),
            model: "claude-3-5-sonnet".into(),
            tier: "frontier_reasoning".into(),
            decision_source: "fast_router_int8".into(),
            cache_status: "MISS".into(),
            tenant_id: "acme".into(),
            status_code: 200,
            prompt_tokens: 120,
            completion_tokens: 45,
            actual_cost_usd: 0.0012,
            net_saved_usd: 0.0005,
        };
        let payload = build_otlp_export_payload("loom-proxy", &[span]);
        let s = &payload["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
        assert_eq!(s["traceId"], "4bf92f3577b34da6a3ce929d0e0e4736");
        assert_eq!(s["spanId"], "00f067aa0ba902b7");
        assert_eq!(s["status"]["code"], 1);
        let attrs = s["attributes"].as_array().unwrap();
        assert!(attrs.iter().any(|a| a["key"] == "gen_ai.request.model"
            && a["value"]["stringValue"] == "claude-3-5-sonnet"));
        assert!(attrs.iter().any(|a| a["key"] == "loom.routing.tier"
            && a["value"]["stringValue"] == "frontier_reasoning"));
    }
}
