use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::{EndpointConfig, RoutingPolicy};
use loom_proxy::proxy::ProxyState;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn test_hedged_request_slashes_tail_latency_and_respects_budget_ratio() {
    let brain = MockServer::start().await;
    let slow_replica = MockServer::start().await;
    let fast_replica = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.96,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    // Slow replica stalls for 400ms
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(400))
                .set_body_json(json!({
                    "id": "chatcmpl-slow",
                    "object": "chat.completion",
                    "model": "loom-local-small-8b",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-slow"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}
                })),
        )
        .mount(&slow_replica)
        .await;

    // Fast replica responds in 5ms
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(5))
                .set_body_json(json!({
                    "id": "chatcmpl-fast",
                    "object": "chat.completion",
                    "model": "loom-local-small-8b",
                    "choices": [{"index": 0, "message": {"role": "assistant", "content": "from-fast"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 8, "completion_tokens": 2, "total_tokens": 10}
                })),
        )
        .mount(&fast_replica)
        .await;

    // 1. Enable hedging after 30ms with full hedge ratio -> fast replica wins well below 400ms!
    let mut policy = RoutingPolicy::fallback_default(&slow_replica.uri());
    {
        let small = policy.tiers.get_mut("local_small").unwrap();
        small.hedge_after_ms = Some(30);
        small.max_hedge_ratio = 1.0;
        small.endpoints = vec![
            EndpointConfig {
                url: format!("{}/v1/chat/completions", slow_replica.uri()),
                provider: None,
                region: None,
                weight: 100.0, // strongly bias primary selection toward slow_replica
            },
            EndpointConfig {
                url: format!("{}/v1/chat/completions", fast_replica.uri()),
                provider: None,
                region: None,
                weight: 1.0,
            },
        ];
    }

    let state = ProxyState::new_for_test(policy, PrefixCache::in_memory(300, 4), &brain.uri());
    let app = build_router(Arc::clone(&state));

    let t0 = Instant::now();
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-cache-bypass", "true")
                .body(Body::from(
                    json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "Hedge tail latency test"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let elapsed_ms = t0.elapsed().as_millis();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["choices"][0]["message"]["content"], "from-fast");
    assert!(
        elapsed_ms < 250,
        "hedged call should cut 400ms tail down to <250ms, took {elapsed_ms}ms"
    );
    assert_eq!(state.metrics.hedged_requests_total.get(), 1);
    assert_eq!(state.metrics.hedged_wins_total.get(), 1);

    // 2. When max_hedge_ratio = 0.0, hedging is strictly suppressed by HedgeBudget
    let mut policy_zero = RoutingPolicy::fallback_default(&slow_replica.uri());
    {
        let small = policy_zero.tiers.get_mut("local_small").unwrap();
        small.hedge_after_ms = Some(20);
        small.max_hedge_ratio = 0.0;
        small.endpoints = vec![
            EndpointConfig {
                url: format!("{}/v1/chat/completions", slow_replica.uri()),
                provider: None,
                region: None,
                weight: 100.0,
            },
            EndpointConfig {
                url: format!("{}/v1/chat/completions", fast_replica.uri()),
                provider: None,
                region: None,
                weight: 1.0,
            },
        ];
    }
    let state_zero =
        ProxyState::new_for_test(policy_zero, PrefixCache::in_memory(300, 4), &brain.uri());
    let app_zero = build_router(Arc::clone(&state_zero));
    let resp_zero = app_zero
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-cache-bypass", "true")
                .body(Body::from(
                    json!({
                        "model": "auto",
                        "messages": [{"role": "user", "content": "No hedge budget test"}]
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_zero.status(), StatusCode::OK);
    assert_eq!(state_zero.metrics.hedged_requests_total.get(), 0);
}
