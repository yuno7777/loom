use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::RoutingPolicy;
use loom_proxy::proxy::ProxyState;
use serde_json::json;
use std::time::Duration;
use tower::ServiceExt;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn openai_json_body(model: &str, text: &str) -> serde_json::Value {
    json!({
        "id": "chatcmpl-test",
        "object": "chat.completion",
        "created": 1700000000,
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": text },
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 100,
            "completion_tokens": 50,
            "total_tokens": 150
        }
    })
}

#[tokio::test]
async fn test_cache_miss_then_hit_and_headers() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "laya_local",
            "confidence": 0.94,
            "blocked": false,
            "injection_probability": 0.01,
            "latency_ms": 4.2
        })))
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_json_body("loom-local-small-8b", "Tokyo")),
        )
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy, PrefixCache::in_memory(3600, 2), &brain.uri());
    let app = build_router(state.clone());

    let body = json!({
        "model": "auto",
        "messages": [
            {"role": "system", "content": "You are concise."},
            {"role": "user", "content": "Capital of Japan?"}
        ]
    });

    // First request: MISS
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(resp1.headers().get("x-loom-cache").unwrap(), "MISS");
    assert_eq!(resp1.headers().get("x-loom-tier").unwrap(), "local_small");
    assert_eq!(
        resp1.headers().get("x-loom-decision-source").unwrap(),
        "laya_local"
    );
    let latency1: f64 = resp1
        .headers()
        .get("x-loom-latency-ms")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(latency1 >= 0.0);
    let saved1: f64 = resp1
        .headers()
        .get("x-loom-cost-saved-usd")
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(saved1 > 0.0);

    // Second identical request: HIT
    let resp2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(resp2.headers().get("x-loom-cache").unwrap(), "HIT");
    assert_eq!(
        resp2.headers().get("x-loom-decision-source").unwrap(),
        "cache"
    );
    assert_eq!(resp2.headers().get("x-loom-tier").unwrap(), "local_small");

    // Third request with shared prefix (first 2 messages) + novel 3rd message -> prefix cache hit metric increments
    let body3 = json!({
        "model": "auto",
        "messages": [
            {"role": "system", "content": "You are concise."},
            {"role": "user", "content": "Capital of Japan?"},
            {"role": "user", "content": "And its population?"}
        ]
    });
    let resp3 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body3.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp3.status(), StatusCode::OK);
    assert_eq!(resp3.headers().get("x-loom-cache").unwrap(), "MISS");
    assert_eq!(state.metrics.prefix_cache_hits_total.get(), 1);
}

#[tokio::test]
async fn test_automatic_tier_failover_on_429_and_502() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "laya_local",
            "confidence": 0.91
        })))
        .mount(&brain)
        .await;

    // local_small returns 429
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("x-loom-target-tier", "local_small"))
        .respond_with(ResponseTemplate::new(429).set_body_json(json!({"error": "rate_limited"})))
        .mount(&upstream)
        .await;

    // local_medium succeeds
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("x-loom-target-tier", "local_medium"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_json_body("loom-local-medium-32b", "Failover OK")),
        )
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy, PrefixCache::disabled(), &brain.uri());
    let app = build_router(state.clone());

    let body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Hello"}]
    });

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-loom-tier").unwrap(), "local_medium");
    let metrics_text = state.metrics.render_prometheus();
    assert!(metrics_text.contains("loom_failover_total"));
}

#[tokio::test]
async fn test_sse_streaming_and_cached_replay() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "laya_local",
            "confidence": 0.95
        })))
        .mount(&brain)
        .await;

    let sse_body = concat!(
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi \"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"there\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n"
    );

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("content-type", "text/event-stream")
                .set_body_string(sse_body),
        )
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy, PrefixCache::in_memory(3600, 2), &brain.uri());
    let app = build_router(state);

    let body = json!({
        "model": "auto",
        "stream": true,
        "messages": [{"role": "user", "content": "Stream greeting"}]
    });

    // First SSE request: MISS
    let resp1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(resp1.headers().get("x-loom-cache").unwrap(), "MISS");
    assert!(resp1
        .headers()
        .get("content-type")
        .unwrap()
        .to_str()
        .unwrap()
        .contains("text/event-stream"));
    let bytes1 = resp1.into_body().collect().await.unwrap().to_bytes();
    let text1 = String::from_utf8(bytes1.to_vec()).unwrap();
    assert!(text1.contains("data: [DONE]"));

    // Brief yield so background cache write finishes
    tokio::time::sleep(Duration::from_millis(30)).await;

    // Second SSE request: cached replay HIT
    let resp2 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(resp2.headers().get("x-loom-cache").unwrap(), "HIT");
    let bytes2 = resp2.into_body().collect().await.unwrap().to_bytes();
    let text2 = String::from_utf8(bytes2.to_vec()).unwrap();
    assert!(text2.contains("data: [DONE]"));
}

#[tokio::test]
async fn test_stale_request_cancellation_and_safe_default() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    // Brain is slow (500ms) so second request on same session supersedes the first
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_millis(400))
                .set_body_json(json!({
                    "tier": "local_small",
                    "decision_source": "laya_local",
                    "confidence": 0.90
                })),
        )
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(openai_json_body("loom-local-small-8b", "OK")),
        )
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy, PrefixCache::disabled(), &brain.uri());
    let app = build_router(state.clone());

    let body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Slow query"}]
    });

    let app1 = app.clone();
    let b1 = body.to_string();
    let h1 = tokio::spawn(async move {
        app1.oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-session-id", "sess-cancel-test")
                .header("x-request-id", "req-1")
                .body(Body::from(b1))
                .unwrap(),
        )
        .await
        .unwrap()
    });

    tokio::time::sleep(Duration::from_millis(50)).await;

    let resp2 = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-session-id", "sess-cancel-test")
                .header("x-request-id", "req-2")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    let resp1 = h1.await.unwrap();
    assert_eq!(resp1.status().as_u16(), 499);
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(state.metrics.stale_requests_cancelled_total.get(), 1);
}

#[tokio::test]
async fn test_tier3_safe_default_when_brain_down_and_injection_block() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_json_body("loom-local-medium-32b", "Safe default")),
        )
        .mount(&upstream)
        .await;

    // Brain returns 503
    let bad_brain = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&bad_brain)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy.clone(), PrefixCache::disabled(), &bad_brain.uri());
    let app = build_router(state);

    let body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Test safe default"}]
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-loom-tier").unwrap(), "local_medium");
    assert_eq!(
        resp.headers().get("x-loom-decision-source").unwrap(),
        "safe_default"
    );

    // Now test prompt injection block -> 400
    let block_brain = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "heuristic_fallback",
            "confidence": 0.99,
            "blocked": true,
            "injection_probability": 0.96
        })))
        .mount(&block_brain)
        .await;

    let state2 = ProxyState::new_for_test(policy, PrefixCache::disabled(), &block_brain.uri());
    let app2 = build_router(state2);
    let resp_block = app2
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_block.status(), StatusCode::BAD_REQUEST);
    assert_eq!(resp_block.headers().get("x-loom-tier").unwrap(), "blocked");
}

#[tokio::test]
async fn test_test_hooks_ignored_when_disabled() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .and(wiremock::matchers::body_partial_json(json!({
            "force_low_confidence": false
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "laya_local",
            "confidence": 0.94
        })))
        .mount(&brain)
        .await;

    // Upstream fails if x-mock-force-status is leaked!
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("x-mock-force-status", "429"))
        .respond_with(ResponseTemplate::new(429))
        .mount(&upstream)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(openai_json_body("loom-local-small-8b", "Clean")),
        )
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let state = ProxyState::new_for_test(policy, PrefixCache::disabled(), &brain.uri());
    let app = build_router(state);

    let body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Hello"}]
    });
    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-test-force-low-confidence", "true")
                .header("x-mock-force-status", "429")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get("x-loom-tier").unwrap(), "local_small");
}
