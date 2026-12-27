//! Active local-engine discovery and GPU queue-depth health probing for vLLM, SGLang, and Ollama
//! (LOOM-PROVIDER-008).

use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

use crate::providers::{EndpointRuntime, ProviderRegistry};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct EngineTelemetry {
    /// KV-cache / GPU cache utilization ratio in `[0.0, 1.0]`.
    pub gpu_kv_cache_usage: f64,
    /// Number of requests currently waiting in engine scheduling queue.
    pub waiting_requests: u64,
}

/// Parses vLLM and SGLang Prometheus `/metrics` text format into normalized GPU saturation telemetry.
///
/// Supported gauges:
/// - vLLM: `vllm:gpu_cache_usage_perc`, `vllm:kv_cache_usage_perc`, `vllm:num_requests_waiting`
/// - SGLang: `sglang:token_usage`, `sglang:num_queue_reqs`
pub fn parse_prometheus_gpu_metrics(metrics_text: &str) -> EngineTelemetry {
    let mut kv_usage: f64 = 0.0;
    let mut waiting: f64 = 0.0;

    for raw_line in metrics_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Format: metric_name{labels...} value [timestamp]
        let mut parts = line.split_whitespace();
        let Some(metric_with_labels) = parts.next() else {
            continue;
        };
        let Some(val_str) = parts.next() else {
            continue;
        };
        let Ok(val) = val_str.parse::<f64>() else {
            continue;
        };
        if !val.is_finite() || val < 0.0 {
            continue;
        }
        let metric_name = metric_with_labels
            .split('{')
            .next()
            .unwrap_or(metric_with_labels);

        match metric_name {
            "vllm:gpu_cache_usage_perc"
            | "vllm:kv_cache_usage_perc"
            | "sglang:token_usage"
            | "gpu_cache_usage_perc" => {
                // vLLM reports 0.0..=1.0 (some older builds emit 0..100 percentages)
                let norm = if val > 1.0 && val <= 100.0 {
                    val / 100.0
                } else {
                    val
                };
                kv_usage = kv_usage.max(norm.clamp(0.0, 1.0));
            }
            "vllm:num_requests_waiting" | "sglang:num_queue_reqs" | "num_requests_waiting" => {
                waiting += val;
            }
            _ => {}
        }
    }

    EngineTelemetry {
        gpu_kv_cache_usage: kv_usage,
        waiting_requests: waiting.round().max(0.0) as u64,
    }
}

/// Derives the base origin (`http://host:port`) from a full chat completions URL.
pub fn derive_engine_origin(endpoint_url: &str) -> Option<String> {
    let trimmed = endpoint_url.trim();
    let scheme_end = trimmed.find("://")?;
    let after_scheme = &trimmed[scheme_end + 3..];
    let host_port = after_scheme.split('/').next()?;
    if host_port.is_empty() {
        return None;
    }
    Some(format!("{}{}", &trimmed[..scheme_end + 3], host_port))
}

/// Probes a single local inference endpoint's `/metrics` and `/v1/models` (or Ollama `/api/tags`),
/// updating `EndpointRuntime`'s lock-free GPU saturation atomics and discovered model list.
pub async fn probe_endpoint_once(client: &reqwest::Client, ep: &Arc<EndpointRuntime>) {
    let Some(origin) = derive_engine_origin(&ep.url) else {
        return;
    };

    // 1. Scrape Prometheus GPU KV-cache & queue depth metrics
    let metrics_url = format!("{origin}/metrics");
    if let Ok(resp) = client
        .get(&metrics_url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(text) = resp.text().await {
                let tele = parse_prometheus_gpu_metrics(&text);
                ep.set_gpu_telemetry(tele.gpu_kv_cache_usage, tele.waiting_requests);
            }
        }
    }

    // 2. Discover loaded models via OpenAI `/v1/models` (vLLM / SGLang) or Ollama `/api/tags`
    let models_url = format!("{origin}/v1/models");
    let mut found_models = Vec::new();
    if let Ok(resp) = client
        .get(&models_url)
        .timeout(Duration::from_millis(1500))
        .send()
        .await
    {
        if resp.status().is_success() {
            if let Ok(val) = resp.json::<Value>().await {
                if let Some(arr) = val.get("data").and_then(|v| v.as_array()) {
                    for item in arr {
                        if let Some(id) = item.get("id").and_then(|v| v.as_str()) {
                            found_models.push(id.to_string());
                        }
                    }
                }
            }
        }
    }
    if found_models.is_empty() {
        let ollama_url = format!("{origin}/api/tags");
        if let Ok(resp) = client
            .get(&ollama_url)
            .timeout(Duration::from_millis(1500))
            .send()
            .await
        {
            if resp.status().is_success() {
                if let Ok(val) = resp.json::<Value>().await {
                    if let Some(arr) = val.get("models").and_then(|v| v.as_array()) {
                        for item in arr {
                            if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                                found_models.push(name.to_string());
                            }
                        }
                    }
                }
            }
        }
    }
    if !found_models.is_empty() {
        ep.set_discovered_models(found_models);
    }
}

/// Spawns an optional background polling loop probing self-hosted endpoints every `interval_secs`.
pub fn spawn_engine_probe_loop(providers: Arc<ProviderRegistry>, interval_secs: u64) {
    let interval = Duration::from_secs(interval_secs.max(2));
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_millis(1000))
        .timeout(Duration::from_millis(2000))
        .build()
        .expect("engine probe client");

    tokio::spawn(async move {
        loop {
            let endpoints = providers.all_endpoints();
            for ep in endpoints {
                probe_endpoint_once(&client, &ep).await;
            }
            tokio::time::sleep(interval).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EndpointConfig, RoutingPolicy};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn test_parse_vllm_and_sglang_prometheus_metrics() {
        let vllm = r#"
# HELP vllm:gpu_cache_usage_perc GPU KV-cache usage.
# TYPE vllm:gpu_cache_usage_perc gauge
vllm:gpu_cache_usage_perc{model_name="llama-3.1-8b"} 0.952
vllm:num_requests_waiting{model_name="llama-3.1-8b"} 14.0
"#;
        let t1 = parse_prometheus_gpu_metrics(vllm);
        assert!((t1.gpu_kv_cache_usage - 0.952).abs() < 1e-6);
        assert_eq!(t1.waiting_requests, 14);

        let sglang = r#"
sglang:token_usage{tp_rank="0"} 0.64
sglang:num_queue_reqs{tp_rank="0"} 5
"#;
        let t2 = parse_prometheus_gpu_metrics(sglang);
        assert!((t2.gpu_kv_cache_usage - 0.64).abs() < 1e-6);
        assert_eq!(t2.waiting_requests, 5);
    }

    #[tokio::test]
    async fn test_saturated_vllm_replica_automatically_sheds_traffic() {
        let hot_vllm = MockServer::start().await;
        let cool_vllm = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/metrics"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(
                    "vllm:gpu_cache_usage_perc 0.96\nvllm:num_requests_waiting 40\n",
                ),
            )
            .mount(&hot_vllm)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": "qwen2.5-32b"}]})),
            )
            .mount(&hot_vllm)
            .await;

        Mock::given(method("GET"))
            .and(path("/metrics"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(
                    "vllm:gpu_cache_usage_perc 0.22\nvllm:num_requests_waiting 1\n",
                ),
            )
            .mount(&cool_vllm)
            .await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({"data": [{"id": "qwen2.5-32b"}]})),
            )
            .mount(&cool_vllm)
            .await;

        let mut policy = RoutingPolicy::fallback_default(&hot_vllm.uri());
        let tier = policy.tiers.get_mut("local_small").unwrap();
        tier.kv_cache_affinity = true;
        tier.endpoints = vec![
            EndpointConfig {
                url: format!("{}/v1/chat/completions", hot_vllm.uri()),
                provider: None,
                region: None,
                weight: 1.0,
            },
            EndpointConfig {
                url: format!("{}/v1/chat/completions", cool_vllm.uri()),
                provider: None,
                region: None,
                weight: 1.0,
            },
        ];

        let reg = ProviderRegistry::from_policy(&policy, true);
        let client = reqwest::Client::new();
        for ep in reg.all_endpoints() {
            probe_endpoint_once(&client, &ep).await;
        }

        let eps = reg.endpoints_for_tier("local_small");
        assert!(eps[0].is_gpu_saturated());
        assert!(!eps[1].is_gpu_saturated());
        assert_eq!(eps[1].discovered_models(), vec!["qwen2.5-32b".to_string()]);

        // Even with KV affinity enabled, traffic must shed off the 96%-saturated hot replica!
        for prefix_hash in 1u64..=20 {
            let (chosen, _) = reg
                .select_endpoint_with_affinity(
                    "local_small",
                    None,
                    Some(prefix_hash),
                    Some(&eps[0].url),
                    true,
                    1.25,
                )
                .unwrap();
            assert_eq!(
                chosen.url, eps[1].url,
                "96% saturated vLLM replica should shed traffic to cool replica"
            );
        }
    }
}
