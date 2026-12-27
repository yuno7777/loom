use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::auth::AuthConfig;
use loom_proxy::build_router;
use loom_proxy::config::{ProxyConfig, RoutingPolicy};
use loom_proxy::proxy::ProxyState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_wave1_closed_feedback_loop_and_admin_research_stats() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .and(header("x-loom-internal-token", "tok-wave1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.96,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/feedback"))
        .and(header("x-loom-internal-token", "tok-wave1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "status": "recorded",
            "aci_updated": false,
            "bandit_updated": true,
            "bandit_reward": 1.0
        })))
        .expect(1..)
        .mount(&brain)
        .await;

    Mock::given(method("GET"))
        .and(path("/v1/research/stats"))
        .and(header("x-loom-internal-token", "tok-wave1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "aci": {"enabled": true, "alpha_t": 0.048, "current_q_hat": 0.15, "decisions_total": 5, "escalations_total": 1, "feedback_updates_total": 3, "observed_under_routings": 0},
            "bandit": {"enabled": true, "alpha": 0.55, "updates_total": 3, "arm_selections": {"local_small": 2, "local_medium": 1, "frontier_reasoning": 0}},
            "semantic_cache": {"enabled": true, "similarity_threshold": 0.9, "lookups": 4, "hits": 1, "misses": 2, "guardrail_bypasses": 1, "bypass_reasons": {}}
        })))
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-w1",
            "object": "chat.completion",
            "model": "loom-local-small-8b",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Paris is the capital of France."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 10, "completion_tokens": 8, "total_tokens": 18}
        })))
        .mount(&upstream)
        .await;

    let yaml = format!(
        r#"
version: "2.0"
baseline_tier: frontier_reasoning
cascade:
  local_confidence_threshold: 0.85
  block_on_prompt_injection: true
  injection_probability_threshold: 0.70
  brain_timeout_ms: 2000
  safe_default_tier: local_medium
cache:
  enabled: false
  ttl_seconds: 60
  prefix_window_messages: 4
  bypass_header: X-Loom-Cache-Bypass
circuit_breaker:
  failure_threshold: 5
  recovery_timeout_ms: 15000
  half_open_max_probes: 2
tiers:
  local_small:
    model_id: loom-local-small-8b
    upstream_url: "{up}/v1/chat/completions"
    input_cost_per_1m_usd: 0.05
    output_cost_per_1m_usd: 0.10
    failover_chain: ["local_medium"]
  local_medium:
    model_id: loom-local-medium-32b
    upstream_url: "{up}/v1/chat/completions"
    input_cost_per_1m_usd: 0.25
    output_cost_per_1m_usd: 0.60
    failover_chain: ["frontier_reasoning"]
  frontier_reasoning:
    model_id: loom-frontier-reasoning
    upstream_url: "{up}/v1/chat/completions"
    input_cost_per_1m_usd: 5.00
    output_cost_per_1m_usd: 15.00
    failover_chain: ["local_medium"]
"#,
        up = upstream.uri()
    );
    let policy = RoutingPolicy::from_yaml_str(&yaml).unwrap();
    let cfg = ProxyConfig {
        port: 0,
        brain_url: brain.uri(),
        redis_url: None,
        policy_path: "configs/routing_policy.yaml".into(),
        policy,
        allow_test_hooks: false,
        allow_private_upstreams: true,
        auth: AuthConfig::disabled_local(),
        cors_allowed_origins: vec![],
        max_body_bytes: 1_048_576,
        max_concurrent_requests: 64,
        shutdown_grace_secs: 2,
        embedded_router: false,
        egress_redaction_enabled: false,
        billing_jsonl_path: None,
        internal_auth_token: Some("tok-wave1".into()),
        distributed_sync_enabled: false,
    };
    let state: Arc<ProxyState> = ProxyState::from_config(cfg).await;
    let app = build_router(state);

    // 1. Dispatch a chat completion and confirm non-blocking feedback hits /v1/feedback
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "What is the capital of France?"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Allow the fire-and-forget Tokio feedback task to deliver POST /v1/feedback
    tokio::time::sleep(Duration::from_millis(120)).await;
    let reqs = brain.received_requests().await.unwrap_or_default();
    let fb_req = reqs
        .iter()
        .find(|r| r.url.path() == "/v1/feedback")
        .expect("loom-proxy must emit POST /v1/feedback asynchronously after completion");
    let fb_json: Value = serde_json::from_slice(&fb_req.body).unwrap();
    assert_eq!(fb_json["chosen_tier"], "local_small");
    assert_eq!(fb_json["cancelled"], false);
    assert_eq!(fb_json["retried"], false);
    assert!(fb_json["observed_cost_usd"].as_f64().unwrap() >= 0.0);
    assert!(fb_json["observed_ttft_ms"].as_f64().unwrap() >= 0.0);

    // 2. Verify GET /admin/research/stats proxies live brain research controller state
    let stats_resp = app
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/admin/research/stats")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stats_resp.status(), StatusCode::OK);
    let body_bytes = stats_resp.into_body().collect().await.unwrap().to_bytes();
    let stats_json: Value = serde_json::from_slice(&body_bytes).unwrap();
    assert_eq!(stats_json["aci"]["enabled"], true);
    assert_eq!(stats_json["bandit"]["updates_total"], 3);
    assert_eq!(stats_json["semantic_cache"]["hits"], 1);
}
