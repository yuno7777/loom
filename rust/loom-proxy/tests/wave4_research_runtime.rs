use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::auth::{parse_secret_or_sha256, AuthConfig, KeyRole, VirtualKeyRecord};
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::RoutingPolicy;
use loom_proxy::proxy::ProxyState;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn key_rec(id: &str, tenant: &str, role: KeyRole, secret: &str) -> VirtualKeyRecord {
    VirtualKeyRecord {
        key_id: id.into(),
        tenant_id: tenant.into(),
        role,
        key_sha256: parse_secret_or_sha256(secret).unwrap(),
        allowed_tiers: None,
        soft_budget_usd: None,
        max_budget_usd: None,
        rate_limit_rpm: None,
        rate_limit_tpm: None,
        cache_namespace: tenant.into(),
        expires_at_epoch_secs: None,
        revoked: false,
    }
}

#[tokio::test]
async fn test_wave4_per_tenant_int8_student_hot_swap_and_validation() {
    let upstream = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-w4-student",
            "object": "chat.completion",
            "model": "mock-model",
            "choices": [{
                "index": 0,
                "message": {"role": "assistant", "content": "Tokyo is the capital of Japan."},
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 12, "completion_tokens": 8, "total_tokens": 20}
        })))
        .mount(&upstream)
        .await;

    let policy = RoutingPolicy::fallback_default(&upstream.uri());
    let auth = AuthConfig::required(vec![
        key_rec("adm", "ops", KeyRole::Admin, "sk-w4-admin"),
        key_rec("k-acme", "acme-distill", KeyRole::Inference, "sk-w4-acme"),
        key_rec("k-other", "other-tenant", KeyRole::Inference, "sk-w4-other"),
    ]);

    let mut cfg = loom_proxy::config::ProxyConfig {
        port: 0,
        brain_url: "http://127.0.0.1:1".into(),
        redis_url: None,
        policy_path: "configs/routing_policy.yaml".into(),
        policy,
        allow_test_hooks: false,
        allow_private_upstreams: true,
        embedded_router: true,
        egress_redaction_enabled: false,
        billing_jsonl_path: None,
        internal_auth_token: None,
        distributed_sync_enabled: false,
        auth,
        cors_allowed_origins: vec![],
        max_body_bytes: 2 * 1024 * 1024,
        max_concurrent_requests: 128,
        shutdown_grace_secs: 5,
    };
    cfg.policy.cache.enabled = false;
    let state = ProxyState::from_config(cfg).await;
    let app = build_router(state);

    // 1. Malformed weights rejected cleanly with 422
    let bad_swap = Request::builder()
        .method("POST")
        .uri("/admin/router/weights")
        .header("content-type", "application/json")
        .header("authorization", "Bearer sk-w4-admin")
        .body(Body::from(
            json!({
                "tenant_id": "acme-distill",
                "weights": {
                    "dim": 16, "hidden": 4,
                    "w1_scale": 0.1, "w2_scale": 0.1,
                    "w1_q": [0, 1], "b1": [0.0, 0.0, 0.0, 0.0],
                    "w2_q": [0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
                    "b2": [0.0, 0.0, 0.0]
                }
            })
            .to_string(),
        ))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(bad_swap).await.unwrap().status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );

    // 2. Push valid custom tenant INT8 student strongly biased toward `local_medium` (class 1)
    let dim = 32usize;
    let hidden = 4usize;
    let custom_weights = json!({
        "dim": dim,
        "hidden": hidden,
        "w1_scale": 0.01,
        "w2_scale": 0.01,
        "w1_q": vec![0i8; dim * hidden],
        "b1": vec![1.0f32; hidden],
        "w2_q": vec![0i8; hidden * 3],
        "b2": [-2.0, 6.0, -2.0]
    });
    let good_swap = Request::builder()
        .method("POST")
        .uri("/admin/router/weights")
        .header("content-type", "application/json")
        .header("authorization", "Bearer sk-w4-admin")
        .body(Body::from(
            json!({
                "tenant_id": "acme-distill",
                "weights": custom_weights
            })
            .to_string(),
        ))
        .unwrap();
    let resp = app.clone().oneshot(good_swap).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["status"], "swapped");
    assert_eq!(body["student"]["scope"], "tenant:acme-distill");

    // 3. GET /admin/router/weights lists both global and tenant:acme-distill
    let list_req = Request::builder()
        .method("GET")
        .uri("/admin/router/weights")
        .header("authorization", "Bearer sk-w4-admin")
        .body(Body::empty())
        .unwrap();
    let resp = app.clone().oneshot(list_req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let list_body: Value =
        serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(list_body["students"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["scope"] == "tenant:acme-distill"));

    // 4. Same simple prompt routes to `local_medium` via `embedded_rust_tenant_student` for acme-distill,
    //    while `other-tenant` remains unaffected on global `embedded_rust_int8_student` -> `local_small`!
    let prompt_payload = json!({
        "model": "auto",
        "messages": [{"role": "user", "content": "What is the capital of Japan?"}]
    })
    .to_string();

    let acme_req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("authorization", "Bearer sk-w4-acme")
        .body(Body::from(prompt_payload.clone()))
        .unwrap();
    let acme_resp = app.clone().oneshot(acme_req).await.unwrap();
    assert_eq!(acme_resp.status(), StatusCode::OK);
    assert_eq!(
        acme_resp.headers().get("x-loom-tier").unwrap(),
        "local_medium"
    );
    assert_eq!(
        acme_resp.headers().get("x-loom-decision-source").unwrap(),
        "embedded_rust_tenant_student"
    );

    let other_req = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .header("authorization", "Bearer sk-w4-other")
        .body(Body::from(prompt_payload))
        .unwrap();
    let other_resp = app.oneshot(other_req).await.unwrap();
    assert_eq!(other_resp.status(), StatusCode::OK);
    assert_eq!(
        other_resp.headers().get("x-loom-tier").unwrap(),
        "local_small"
    );
    assert_eq!(
        other_resp.headers().get("x-loom-decision-source").unwrap(),
        "embedded_rust_int8_student"
    );
}

#[tokio::test]
async fn test_wave4_speculative_cascade_accepts_good_draft_and_escalates_weak_draft_with_honest_cost(
) {
    let draft_upstream = MockServer::start().await;
    let frontier_upstream = MockServer::start().await;
    let brain = MockServer::start().await;

    // Brain always recommends frontier_reasoning
    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "frontier_reasoning",
            "decision_source": "fast_router_int8",
            "confidence": 0.91,
            "blocked": false,
            "injection_probability": 0.01,
            "latency_ms": 0.25,
            "escalated": false
        })))
        .mount(&brain)
        .await;

    let frontier_calls = Arc::new(AtomicUsize::new(0));
    let fc_clone = Arc::clone(&frontier_calls);

    // Case A: Draft returns high-quality substantive answer -> DRAFT_ACCEPTED (frontier never called)
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("x-loom-target-tier", "local_small"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-draft-ok",
            "object": "chat.completion",
            "model": "loom-local-small-8b",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "Paxos guarantees safety because every two quorums intersect in at least one acceptor, preserving the highest-numbered accepted proposal."
                },
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 100, "completion_tokens": 40, "total_tokens": 140}
        })))
        .up_to_n_times(1)
        .mount(&draft_upstream)
        .await;

    // Case B: Draft returns low-confidence refusal -> rejected -> escalated to frontier
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .and(header("x-loom-target-tier", "local_small"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-draft-weak",
            "object": "chat.completion",
            "model": "loom-local-small-8b",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "I'm not sure how to derive the complete Byzantine safety proof here."
                },
                "finish_reason": "stop"
            }],
            "usage": {"prompt_tokens": 200, "completion_tokens": 50, "total_tokens": 250}
        })))
        .mount(&draft_upstream)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(move |_req: &wiremock::Request| {
            fc_clone.fetch_add(1, Ordering::SeqCst);
            ResponseTemplate::new(200).set_body_json(json!({
                "id": "chatcmpl-frontier-esc",
                "object": "chat.completion",
                "model": "loom-frontier-reasoning",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": "Formal PBFT safety proof: for n = 3f + 1 replicas, any two quorums of size 2f + 1 intersect in at least f + 1 nodes, guaranteeing at least one honest replica."
                    },
                    "finish_reason": "stop"
                }],
                "usage": {"prompt_tokens": 200, "completion_tokens": 60, "total_tokens": 260}
            }))
        })
        .mount(&frontier_upstream)
        .await;

    let mut policy = RoutingPolicy::fallback_default(&frontier_upstream.uri());
    policy.cache.enabled = false;
    policy.speculative_cascade.enabled = true;
    policy.speculative_cascade.draft_tier = "local_small".into();
    policy.speculative_cascade.escalate_tier = "frontier_reasoning".into();
    policy.speculative_cascade.min_draft_chars = 24;
    if let Some(small) = policy.tiers.get_mut("local_small") {
        small.upstream_url = format!("{}/v1/chat/completions", draft_upstream.uri());
    }

    let state = ProxyState::new_for_test(policy, PrefixCache::disabled(), &brain.uri());
    let app = build_router(Arc::clone(&state));

    // Request 1 -> DRAFT_ACCEPTED
    let req1 = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "auto",
                "messages": [{"role": "user", "content": "Explain why Paxos quorums ensure safety."}]
            })
            .to_string(),
        ))
        .unwrap();
    let resp1 = app.clone().oneshot(req1).await.unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);
    assert_eq!(resp1.headers().get("x-loom-tier").unwrap(), "local_small");
    assert_eq!(
        resp1.headers().get("x-loom-speculative").unwrap(),
        "DRAFT_ACCEPTED"
    );
    assert_eq!(frontier_calls.load(Ordering::SeqCst), 0);
    assert_eq!(state.metrics.speculative_draft_accepted_total.get(), 1);
    assert_eq!(state.metrics.speculative_escalated_total.get(), 0);

    // Request 2 -> ESCALATED with honest draft spend recorded in retry_wasted_usd
    let req2 = Request::builder()
        .method("POST")
        .uri("/v1/chat/completions")
        .header("content-type", "application/json")
        .body(Body::from(
            json!({
                "model": "auto",
                "messages": [{"role": "user", "content": "Prove PBFT safety for 3f + 1 replicas."}]
            })
            .to_string(),
        ))
        .unwrap();
    let resp2 = app.oneshot(req2).await.unwrap();
    assert_eq!(resp2.status(), StatusCode::OK);
    assert_eq!(
        resp2.headers().get("x-loom-tier").unwrap(),
        "frontier_reasoning"
    );
    assert_eq!(
        resp2.headers().get("x-loom-speculative").unwrap(),
        "ESCALATED"
    );
    let wasted: f64 = resp2
        .headers()
        .get("x-loom-retry-wasted-usd")
        .expect("draft spend must be exposed in x-loom-retry-wasted-usd")
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!(
        wasted > 0.0,
        "expected positive wasted draft cost, got {wasted}"
    );
    assert_eq!(frontier_calls.load(Ordering::SeqCst), 1);
    assert_eq!(state.metrics.speculative_escalated_total.get(), 1);
    assert!(state.metrics.retry_wasted_usd_total.get() > 0.0);

    let body2: Value =
        serde_json::from_slice(&resp2.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert!(body2["choices"][0]["message"]["content"]
        .as_str()
        .unwrap()
        .contains("Formal PBFT safety proof"));
}
