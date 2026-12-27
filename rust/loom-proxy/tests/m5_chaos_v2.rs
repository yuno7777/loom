use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::RoutingPolicy;
use loom_proxy::proxy::ProxyState;
use mock_upstream::chaos::{ChaosConfig, ChaosState, TierChaosProfile};
use serde_json::json;
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn spawn_mock_upstream(cfg: ChaosConfig) -> String {
    let state = Arc::new(ChaosState::new(cfg));
    let app = mock_upstream::build_router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn test_chaos_v2_stream_faults_zero_cache_corruption_and_zero_probe_leaks() {
    let brain = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.95,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    let mut tiers = HashMap::new();
    tiers.insert(
        "local_small".to_string(),
        TierChaosProfile {
            ttft_ms: 2,
            itl_ms: 1,
            tokens_per_response: 6,
            error_429_rate: 0.10,
            error_502_rate: 0.10,
            pre_first_token_abort_rate: 0.15,
            mid_stream_abort_rate: 0.20,
            malformed_sse_rate: 0.15,
            error_in_200_sse_rate: 0.15,
            stall_rate: 0.10,
            stall_ms: 60,
            lognormal_sigma: 0.30,
            tool_calls_rate: 0.5,
            ..TierChaosProfile::default()
        },
    );
    tiers.insert(
        "local_medium".to_string(),
        TierChaosProfile {
            ttft_ms: 2,
            itl_ms: 1,
            tokens_per_response: 6,
            tool_calls_rate: 1.0,
            ..TierChaosProfile::default()
        },
    );
    tiers.insert(
        "frontier_reasoning".to_string(),
        TierChaosProfile {
            ttft_ms: 2,
            itl_ms: 1,
            tokens_per_response: 6,
            ..TierChaosProfile::default()
        },
    );
    let mut profiles = HashMap::new();
    profiles.insert("chaos_v2".to_string(), tiers);
    let chaos_cfg = ChaosConfig {
        version: "2.0".into(),
        seed: 777,
        profiles,
        active_profile: "chaos_v2".into(),
    };

    let upstream_url = spawn_mock_upstream(chaos_cfg).await;
    let mut policy = RoutingPolicy::fallback_default(&upstream_url);
    policy.timeouts.ttft_timeout_ms = 30;
    policy.circuit_breaker.failure_threshold = 3;
    policy.circuit_breaker.recovery_timeout_ms = 40;
    let cache = PrefixCache::in_memory(300, 4);
    let state = ProxyState::new_for_test(policy, cache, &brain.uri());
    let app = build_router(Arc::clone(&state));

    // Fire 40 concurrent SSE requests under mixed Chaos v2 faults
    let mut tasks = Vec::new();
    for i in 0..40usize {
        let app_c = app.clone();
        tasks.push(tokio::spawn(async move {
            let body = json!({
                "model": "auto",
                "stream": true,
                "messages": [{"role": "user", "content": format!("chaos v2 stream prompt #{i}")}],
                "tools": [{"type": "function", "function": {"name": "search_docs", "parameters": {"type": "object"}}}]
            })
            .to_string();
            let req = Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            let resp = app_c.oneshot(req).await.unwrap();
            let status = resp.status();
            let bytes = resp.into_body().collect().await.unwrap().to_bytes();
            (i, status, String::from_utf8_lossy(&bytes).to_string())
        }));
    }

    let mut clean_complete = 0usize;
    let mut saw_tool_calls = false;
    for t in tasks {
        let (_i, status, text) = t.await.unwrap();
        assert!(
            status == StatusCode::OK || status == StatusCode::BAD_GATEWAY,
            "unexpected status under chaos v2: {status}"
        );
        if status == StatusCode::OK && text.contains("[DONE]") && !text.contains("event: error") {
            clean_complete += 1;
        }
        if text.contains("tool_calls") {
            saw_tool_calls = true;
        }
    }

    assert!(clean_complete > 0, "expected healthy failover completions");
    assert!(saw_tool_calls, "expected tool_calls SSE delta emission");

    // Verify ZERO cache corruption: re-querying all prompts must NEVER return a cached error/corrupt stream!
    for i in 0..40usize {
        let req_obj: loom_proxy::types::ChatCompletionRequest = serde_json::from_value(json!({
            "model": "auto",
            "stream": true,
            "messages": [{"role": "user", "content": format!("chaos v2 stream prompt #{i}")}],
            "tools": [{"type": "function", "function": {"name": "search_docs", "parameters": {"type": "object"}}}]
        }))
        .unwrap();
        let keys = state.cache.keys_v2("local", "1.0", "1", &req_obj);
        if let Ok(Some(cached)) = state.cache.get_full(&keys.full_key).await {
            let joined = cached.sse_chunks.unwrap_or_default().join("");
            assert!(
                joined.contains("[DONE]"),
                "corrupt truncated stream found in cache for prompt #{i}"
            );
            assert!(
                !joined.contains("corrupt_json_frame") && !joined.contains("chaos_stream_error"),
                "malformed/error SSE leaked into cache for prompt #{i}: {joined}"
            );
        }
    }

    // Wait briefly for any spawned SSE tasks to finish and assert zero active requests & zero leaked probes
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(state.task_tracker.active(), 0);
}

#[tokio::test]
async fn test_chaos_v2_correlated_multi_tier_outage_fails_over_to_healthy_tier() {
    let brain = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.95,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    let mut tiers = HashMap::new();
    // Both local_small AND local_medium suffer 100% outage (429 + 502 + 529)
    tiers.insert(
        "local_small".to_string(),
        TierChaosProfile {
            error_429_rate: 0.5,
            error_502_rate: 0.3,
            error_529_rate: 0.2,
            ..TierChaosProfile::default()
        },
    );
    tiers.insert(
        "local_medium".to_string(),
        TierChaosProfile {
            error_429_rate: 0.4,
            error_502_rate: 0.4,
            error_529_rate: 0.2,
            ..TierChaosProfile::default()
        },
    );
    tiers.insert(
        "frontier_reasoning".to_string(),
        TierChaosProfile {
            ttft_ms: 1,
            tokens_per_response: 4,
            ..TierChaosProfile::default()
        },
    );
    let mut profiles = HashMap::new();
    profiles.insert("correlated".to_string(), tiers);
    let upstream_url = spawn_mock_upstream(ChaosConfig {
        version: "2.0".into(),
        seed: 99,
        profiles,
        active_profile: "correlated".into(),
    })
    .await;

    let mut policy = RoutingPolicy::fallback_default(&upstream_url);
    policy.retry.min_retries_per_sec = 50;
    let state = ProxyState::new_for_test(policy, PrefixCache::disabled(), &brain.uri());
    let app = build_router(Arc::clone(&state));

    let body = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "Survive correlated outage"}]
    })
    .to_string();

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get("x-loom-tier").unwrap(),
        "frontier_reasoning"
    );
}
