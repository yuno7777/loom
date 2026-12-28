use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::auth::{parse_secret_or_sha256, AuthConfig, KeyRole, VirtualKeyRecord};
use loom_proxy::build_router;
use loom_proxy::cache::PrefixCache;
use loom_proxy::config::RoutingPolicy;
use loom_proxy::proxy::ProxyState;
use loom_proxy::store::ControlPlaneStore;
use serde_json::{json, Value};
use tower::ServiceExt;

fn make_admin_key() -> VirtualKeyRecord {
    VirtualKeyRecord {
        key_id: "root-admin".into(),
        tenant_id: "ops".into(),
        role: KeyRole::Admin,
        key_sha256: parse_secret_or_sha256("sk-loom-admin-wave3").unwrap(),
        allowed_tiers: None,
        soft_budget_usd: None,
        max_budget_usd: None,
        rate_limit_rpm: None,
        rate_limit_tpm: None,
        cache_namespace: "ops".into(),
        expires_at_epoch_secs: None,
        revoked: false,
    }
}

#[tokio::test]
async fn test_sqlite_control_plane_persists_keys_revocations_and_policy_history_across_restart() {
    let db_path = std::env::temp_dir().join(format!(
        "loom_wave3_restart_{}.sqlite",
        uuid::Uuid::new_v4()
    ));

    let base_policy = RoutingPolicy::fallback_default("http://127.0.0.1:9999");

    // 1. First boot: create/rotate a virtual key, list sanitized keys, reload policy, and revoke key
    {
        let store = ControlPlaneStore::open(&db_path).expect("open sqlite store");
        let auth = AuthConfig::required(vec![make_admin_key()]);
        let state = ProxyState::new_for_test_with_store(
            base_policy.clone(),
            PrefixCache::disabled(),
            "http://127.0.0.1:9998",
            auth,
            store,
        );
        let app = build_router(state);

        // Rotate/create tenant key
        let rotate_req = Request::builder()
            .method("POST")
            .uri("/admin/keys/rotate")
            .header("content-type", "application/json")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::from(
                json!({
                    "new_key_id": "acme-prod-v1",
                    "tenant_id": "acme",
                    "role": "inference",
                    "secret_or_sha256": "sk-acme-secret-durable",
                    "max_budget_usd": 42.5,
                    "rate_limit_rpm": 120
                })
                .to_string(),
            ))
            .unwrap();
        let resp = app.clone().oneshot(rotate_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // List keys -> verify sanitized view has NO secret or hash field
        let list_req = Request::builder()
            .method("GET")
            .uri("/admin/keys")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(list_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(body["store_enabled"], Value::Bool(true));
        let keys = body["keys"].as_array().unwrap();
        assert_eq!(keys.len(), 2);
        let body_str = body.to_string();
        assert!(!body_str.contains("sk-acme-secret-durable"));
        assert!(!body_str.contains("key_sha256"));

        // Hot-reload policy YAML -> persists revision
        let reload_yaml = r#"
version: "2.4"
baseline_tier: frontier_reasoning
cascade:
  local_confidence_threshold: 0.85
  block_on_prompt_injection: true
  injection_probability_threshold: 0.70
  brain_timeout_ms: 800
  safe_default_tier: local_medium
cache:
  enabled: true
  ttl_seconds: 300
  prefix_window_messages: 4
  bypass_header: X-Loom-Cache-Bypass
circuit_breaker:
  failure_threshold: 5
  recovery_timeout_ms: 15000
  half_open_max_probes: 2
tiers:
  local_small:
    model_id: loom-local-small-8b
    upstream_url: http://127.0.0.1:9999/v1/chat/completions
    input_cost_per_1m_usd: 0.05
    output_cost_per_1m_usd: 0.10
    failover_chain: ["local_medium"]
  local_medium:
    model_id: loom-local-medium-32b
    upstream_url: http://127.0.0.1:9999/v1/chat/completions
    input_cost_per_1m_usd: 0.25
    output_cost_per_1m_usd: 0.60
    failover_chain: ["frontier_reasoning"]
  frontier_reasoning:
    model_id: loom-frontier-reasoning
    upstream_url: http://127.0.0.1:9999/v1/chat/completions
    input_cost_per_1m_usd: 5.00
    output_cost_per_1m_usd: 15.00
    failover_chain: ["local_medium"]
"#;
        let reload_req = Request::builder()
            .method("POST")
            .uri("/admin/reload")
            .header("content-type", "application/json")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::from(json!({"yaml": reload_yaml}).to_string()))
            .unwrap();
        let resp = app.clone().oneshot(reload_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // Create second key and immediately revoke it
        let rotate_req2 = Request::builder()
            .method("POST")
            .uri("/admin/keys/rotate")
            .header("content-type", "application/json")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::from(
                json!({
                    "new_key_id": "acme-revoked-v0",
                    "tenant_id": "acme",
                    "role": "inference",
                    "secret_or_sha256": "sk-acme-revoked-secret"
                })
                .to_string(),
            ))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(rotate_req2).await.unwrap().status(),
            StatusCode::OK
        );

        let revoke_req = Request::builder()
            .method("POST")
            .uri("/admin/keys/revoke")
            .header("content-type", "application/json")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::from(json!({"key_id": "acme-revoked-v0"}).to_string()))
            .unwrap();
        assert_eq!(
            app.clone().oneshot(revoke_req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    // 2. Cold restart with ONLY the root-admin env key + the same SQLite DB path
    {
        let store = ControlPlaneStore::open(&db_path).expect("reopen sqlite store");
        let auth = AuthConfig::required(vec![make_admin_key()]);
        let state = ProxyState::new_for_test_with_store(
            base_policy,
            PrefixCache::disabled(),
            "http://127.0.0.1:9998",
            auth,
            store,
        );
        let app = build_router(state);

        // Active persisted key authenticates cleanly to /v1/models
        let models_ok = Request::builder()
            .method("GET")
            .uri("/v1/models")
            .header("authorization", "Bearer sk-acme-secret-durable")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(models_ok).await.unwrap().status(),
            StatusCode::OK
        );

        // Revoked persisted key remains blocked across restart (401 Unauthorized)
        let models_revoked = Request::builder()
            .method("GET")
            .uri("/v1/models")
            .header("authorization", "Bearer sk-acme-revoked-secret")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            app.clone().oneshot(models_revoked).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // Policy history survived restart
        let hist_req = Request::builder()
            .method("GET")
            .uri("/admin/policy/history")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(hist_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let hist: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert_eq!(hist["store_enabled"], Value::Bool(true));
        let revs = hist["revisions"].as_array().unwrap();
        assert_eq!(revs.len(), 1);
        assert_eq!(revs[0]["version"], "2.4");

        // Persisted audit events survived restart
        let audit_req = Request::builder()
            .method("GET")
            .uri("/admin/audit")
            .header("authorization", "Bearer sk-loom-admin-wave3")
            .body(Body::empty())
            .unwrap();
        let resp = app.oneshot(audit_req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let audit: Value =
            serde_json::from_slice(&resp.into_body().collect().await.unwrap().to_bytes()).unwrap();
        let persisted = audit["persisted_events"].as_array().unwrap();
        assert!(persisted.len() >= 4);
    }

    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
    let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
}

#[test]
fn test_helm_values_default_routing_policy_parses_cleanly() {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let values_path = std::path::Path::new(manifest_dir)
        .join("..")
        .join("..")
        .join("deploy")
        .join("helm")
        .join("loom")
        .join("values.yaml");
    let raw = std::fs::read_to_string(&values_path).expect("read deploy/helm/loom/values.yaml");
    let doc: serde_yaml_ng::Value = serde_yaml_ng::from_str(&raw).expect("valid values.yaml");
    let policy_yaml = doc["routingPolicyYaml"]
        .as_str()
        .expect("routingPolicyYaml string present in Helm values.yaml");
    let parsed = RoutingPolicy::from_yaml_str(policy_yaml)
        .expect("Helm default routingPolicyYaml must parse with Rust RoutingPolicy");
    assert_eq!(parsed.version, "2.0");
    assert!(parsed.cascade.block_on_prompt_injection);
    assert_eq!(parsed.tiers.len(), 3);
}
