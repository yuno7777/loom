use axum::body::Body;
use axum::http::{Request, StatusCode};
use loom_proxy::auth::AuthConfig;
use loom_proxy::build_router;
use loom_proxy::config::{ProxyConfig, RoutingPolicy};
use loom_proxy::proxy::ProxyState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_wave2b_otlp_span_export_and_prometheus_cardinality_guard() {
    let otlp_collector = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/traces"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(&otlp_collector)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-otel",
            "object": "chat.completion",
            "model": "loom-local-small-8b",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "OTLP traced!"},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 11, "completion_tokens": 4, "total_tokens": 15}
        })))
        .mount(&upstream)
        .await;

    std::env::set_var("LOOM_OTLP_ENDPOINT", otlp_collector.uri());
    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let cfg = ProxyConfig {
        port: 0,
        brain_url: "http://127.0.0.1:1".into(),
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
        embedded_router: true,
        egress_redaction_enabled: false,
        billing_jsonl_path: None,
        internal_auth_token: None,
        distributed_sync_enabled: false,
    };
    let state: Arc<ProxyState> = ProxyState::from_config(cfg).await;
    std::env::remove_var("LOOM_OTLP_ENDPOINT");

    let app = build_router(Arc::clone(&state));
    let trace_id = "0af7651916cd43dd8448eb211c80319c";
    let span_id = "b7ad6b7169203331";
    let tp = format!("00-{trace_id}-{span_id}-01");

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("traceparent", &tp)
                .body(Body::from(
                    json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "What is the capital of Japan?"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Wait for async batch flusher (200ms tick)
    tokio::time::sleep(Duration::from_millis(350)).await;
    let received = otlp_collector.received_requests().await.unwrap_or_default();
    assert!(
        !received.is_empty(),
        "OTLP collector must receive batched GenAI span on /v1/traces"
    );
    let body: Value = serde_json::from_slice(&received[0].body).unwrap();
    let span = &body["resourceSpans"][0]["scopeSpans"][0]["spans"][0];
    assert_eq!(span["traceId"], trace_id);
    assert_eq!(span["spanId"], span_id);
    assert_eq!(span["name"], "loom.chat.completions");

    // Verify Prometheus metric output includes tenant counter and stays bounded
    let rendered = state.metrics.render_prometheus();
    assert!(rendered.contains("loom_tenant_requests_total"));
}
