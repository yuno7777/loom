use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::{EndpointConfig, RoutingPolicy};
use loom_proxy::proxy::ProxyState;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request as WireRequest, Respond, ResponseTemplate};

struct CountingDelayedResponder {
    hits: Arc<AtomicUsize>,
    delay_ms: u64,
    body: serde_json::Value,
}

impl Respond for CountingDelayedResponder {
    fn respond(&self, _request: &WireRequest) -> ResponseTemplate {
        self.hits.fetch_add(1, Ordering::SeqCst);
        ResponseTemplate::new(200)
            .set_delay(Duration::from_millis(self.delay_ms))
            .set_body_json(self.body.clone())
    }
}

#[tokio::test]
async fn test_singleflight_64_concurrent_cold_requests_only_hit_brain_and_upstream_once() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    let brain_hits = Arc::new(AtomicUsize::new(0));
    let upstream_hits = Arc::new(AtomicUsize::new(0));

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(CountingDelayedResponder {
            hits: Arc::clone(&brain_hits),
            delay_ms: 25,
            body: json!({
                "tier": "local_small",
                "decision_source": "fast_router_int8",
                "confidence": 0.95,
                "blocked": false
            }),
        })
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CountingDelayedResponder {
            hits: Arc::clone(&upstream_hits),
            delay_ms: 40,
            body: json!({
                "id": "chatcmpl-sf",
                "object": "chat.completion",
                "model": "loom-local-small-8b",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "4"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 12, "completion_tokens": 2, "total_tokens": 14}
            }),
        })
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let cache = PrefixCache::in_memory(300, 4);
    let state = ProxyState::new_for_test(policy, cache, &brain.uri());
    let app = build_router(Arc::clone(&state));

    let payload = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "What is 2 + 2?"}],
        "temperature": 0.0
    })
    .to_string();

    let mut tasks = Vec::new();
    for _ in 0..64 {
        let app_clone = app.clone();
        let body = payload.clone();
        tasks.push(tokio::spawn(async move {
            let req = Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let resp = app_clone.oneshot(req).await.unwrap();
            let status = resp.status();
            let cache_hdr = resp
                .headers()
                .get("x-loom-cache")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let raw = resp.into_body().collect().await.unwrap().to_bytes();
            (status, cache_hdr, raw)
        }));
    }

    let mut coalesced = 0usize;
    let mut missed = 0usize;
    for t in tasks {
        let (status, cache_hdr, raw) = t.await.unwrap();
        assert_eq!(status, StatusCode::OK);
        let val: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(val["choices"][0]["message"]["content"], "4");
        if cache_hdr == "COALESCED" {
            coalesced += 1;
        } else if cache_hdr == "MISS" {
            missed += 1;
        }
    }

    assert_eq!(
        brain_hits.load(Ordering::SeqCst),
        1,
        "expected exactly 1 brain call"
    );
    assert_eq!(
        upstream_hits.load(Ordering::SeqCst),
        1,
        "expected exactly 1 upstream LLM call"
    );
    assert_eq!(missed, 1);
    assert_eq!(coalesced, 63);
    assert_eq!(state.metrics.singleflight_coalesced_total.get(), 63);
}

#[tokio::test]
async fn test_hierarchical_prefix_hits_over_80pct_and_sticky_affinity() {
    let brain = MockServer::start().await;
    let up_a = MockServer::start().await;
    let up_b = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.94,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    let body = json!({
        "id": "chatcmpl-pfx",
        "object": "chat.completion",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 50, "completion_tokens": 5, "total_tokens": 55}
    });
    for srv in [&up_a, &up_b] {
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
            .mount(srv)
            .await;
    }

    let mut policy = RoutingPolicy::fallback_default(&up_a.uri());
    let tier = policy.tiers.get_mut("local_small").unwrap();
    tier.kv_cache_affinity = true;
    tier.endpoints = vec![
        EndpointConfig {
            url: format!("{}/v1/chat/completions", up_a.uri()),
            provider: None,
            region: None,
            weight: 1.0,
        },
        EndpointConfig {
            url: format!("{}/v1/chat/completions", up_b.uri()),
            provider: None,
            region: None,
            weight: 1.0,
        },
    ];

    let cache = PrefixCache::in_memory(300, 4);
    let state = ProxyState::new_for_test(policy, cache, &brain.uri());
    let app = build_router(Arc::clone(&state));

    // Send 10 distinct follow-up turns sharing the same system prompt (all full-key misses, shared prefix!)
    for idx in 0..10 {
        let req_body = json!({
            "model": "auto",
            "messages": [
                {"role": "system", "content": "You are Loom's enterprise SQL assistant."},
                {"role": "user", "content": format!("Write query #{idx} to count users.")}
            ]
        })
        .to_string();
        let req = Request::builder()
            .method("POST")
            .uri("/v1/chat/completions")
            .header("content-type", "application/json")
            .body(Body::from(req_body))
            .unwrap();
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    // 9 out of 10 misses share the system prompt prefix -> 90% (>80% acceptance target!)
    assert_eq!(state.metrics.prefix_cache_hits_total.get(), 9);
    assert!(state.metrics.kv_affinity_hits_total.get() >= 9);
}

#[tokio::test]
async fn test_cache_control_no_store_and_l1_hit_layer_header() {
    let brain = MockServer::start().await;
    let upstream = MockServer::start().await;

    let up_hits = Arc::new(AtomicUsize::new(0));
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
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(CountingDelayedResponder {
            hits: Arc::clone(&up_hits),
            delay_ms: 0,
            body: json!({
                "id": "chatcmpl-cc",
                "object": "chat.completion",
                "choices": [{"index": 0, "message": {"role": "assistant", "content": "secret"}, "finish_reason": "stop"}],
                "usage": {"prompt_tokens": 10, "completion_tokens": 2}
            }),
        })
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let cache = PrefixCache::in_memory(300, 4);
    let state = ProxyState::new_for_test(policy, cache, &brain.uri());
    let app = build_router(Arc::clone(&state));

    let payload = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Sensitive billing summary"}]
    })
    .to_string();

    // 1) Cache-Control: no-store must bypass read AND NOT write to cache
    let r1 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("cache-control", "no-store")
                .body(Body::from(payload.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get("x-loom-cache").unwrap(), "BYPASS");

    // 2) Normal call right after must still MISS because no-store didn't write
    let r2 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(payload.clone()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers().get("x-loom-cache").unwrap(), "MISS");
    assert_eq!(up_hits.load(Ordering::SeqCst), 2);

    // 3) Third call hits bounded L1 TinyLFU cache directly (0 upstream calls)
    let r3 = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(payload))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(r3.status(), StatusCode::OK);
    assert_eq!(r3.headers().get("x-loom-cache").unwrap(), "HIT");
    assert_eq!(r3.headers().get("x-loom-cache-layer").unwrap(), "L1");
    assert_eq!(up_hits.load(Ordering::SeqCst), 2);
    assert_eq!(state.metrics.l1_cache_hits_total.get(), 1);
}

#[tokio::test]
async fn test_blackholed_redis_fails_open_within_bounded_timeout() {
    // Bind a TCP socket that accepts connections and NEVER responds (blackhole simulation)
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _sink = tokio::spawn(async move {
        let mut sockets = Vec::new();
        while let Ok((sock, _)) = listener.accept().await {
            sockets.push(sock);
        }
    });

    let mut policy = RoutingPolicy::fallback_default("http://127.0.0.1:8081");
    policy.cache.redis_timeout_ms = 40;
    policy.cache.redis_connect_timeout_ms = 60;

    let t0 = Instant::now();
    let cache =
        PrefixCache::connect_with_policy(Some(&format!("redis://{addr}")), &policy.cache).await;
    let connect_elapsed = t0.elapsed();
    assert!(
        connect_elapsed < Duration::from_millis(500),
        "blackholed Redis connect blocked too long: {connect_elapsed:?}"
    );
    assert!(!cache.is_redis_connected());

    // Lookups fail open immediately in <100ms
    let req: loom_proxy::types::ChatCompletionRequest = serde_json::from_value(json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "hi"}]
    }))
    .unwrap();
    let keys = cache.keys_v2("t1", "1.0", "1", &req);
    let t1 = Instant::now();
    let res = cache.lookup_full_or_prefix(&keys).await;
    assert!(res.is_ok());
    assert!(t1.elapsed() < Duration::from_millis(50));
}
