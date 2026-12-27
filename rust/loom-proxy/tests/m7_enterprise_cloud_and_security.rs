use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use loom_proxy::auth::AuthConfig;
use loom_proxy::build_router;
use loom_proxy::config::{ProviderConfig, ProviderKind, ProxyConfig, RoutingPolicy};
use loom_proxy::providers::default_chat_url_for_provider;
use loom_proxy::proxy::ProxyState;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tower::ServiceExt;
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[test]
fn test_enterprise_cloud_default_url_builders() {
    let azure_url = default_chat_url_for_provider(
        ProviderKind::AzureOpenAI,
        "https://my-resource.openai.azure.com",
        "gpt-4o-mini",
        Some("2024-10-21"),
        None,
        None,
    );
    assert_eq!(
        azure_url,
        "https://my-resource.openai.azure.com/openai/deployments/gpt-4o-mini/chat/completions?api-version=2024-10-21"
    );

    let bedrock_url = default_chat_url_for_provider(
        ProviderKind::Bedrock,
        "https://bedrock-runtime.us-east-1.amazonaws.com",
        "anthropic.claude-3-5-sonnet-20241022-v2:0",
        None,
        Some("us-east-1"),
        None,
    );
    assert_eq!(
        bedrock_url,
        "https://bedrock-runtime.us-east-1.amazonaws.com/model/anthropic.claude-3-5-sonnet-20241022-v2:0/converse"
    );

    let vertex_url = default_chat_url_for_provider(
        ProviderKind::VertexAI,
        "https://us-central1-aiplatform.googleapis.com",
        "gemini-2.5-flash",
        None,
        Some("us-central1"),
        Some("my-gcp-proj"),
    );
    assert_eq!(
        vertex_url,
        "https://us-central1-aiplatform.googleapis.com/v1/projects/my-gcp-proj/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"
    );
}

#[tokio::test]
async fn test_bedrock_sigv4_converse_azure_vertex_and_internal_brain_auth() {
    // 1. Verify internal service auth token between proxy and brain + Bedrock Converse SigV4
    let brain = MockServer::start().await;
    let bedrock = MockServer::start().await;
    let azure = MockServer::start().await;
    let vertex = MockServer::start().await;

    Mock::given(method("POST"))
        .and(path("/v1/decide"))
        .and(header("x-loom-internal-token", "internal-secret-xyz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "tier": "local_small",
            "decision_source": "fast_router_int8",
            "confidence": 0.95,
            "blocked": false
        })))
        .mount(&brain)
        .await;

    Mock::given(method("POST"))
        .and(path("/model/anthropic.claude-3-5-haiku/converse"))
        .and(header_exists("x-amz-date"))
        .and(header_exists("x-amz-content-sha256"))
        .and(header_exists("authorization"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "output": {
                "message": {
                    "role": "assistant",
                    "content": [{"text": "Hello from Bedrock Converse!"}]
                }
            },
            "stopReason": "end_turn",
            "usage": {"inputTokens": 11, "outputTokens": 5}
        })))
        .mount(&bedrock)
        .await;

    Mock::given(method("POST"))
        .and(path("/openai/deployments/gpt-4o-mini/chat/completions"))
        .and(header("api-key", "azure-secret-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "chatcmpl-az",
            "object": "chat.completion",
            "model": "gpt-4o-mini",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "Hello from Azure!"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 9, "completion_tokens": 4, "total_tokens": 13}
        })))
        .mount(&azure)
        .await;

    Mock::given(method("POST"))
        .and(path("/v1/projects/proj-1/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"))
        .and(header("authorization", "Bearer vertex-oauth-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "candidates": [{
                "content": {"parts": [{"text": "Hello from Vertex AI!"}]},
                "finishReason": "STOP"
            }],
            "usageMetadata": {"promptTokenCount": 7, "candidatesTokenCount": 4}
        })))
        .mount(&vertex)
        .await;

    // Write temporary secret files so test does not mutate global process env vars
    let tmp = std::env::temp_dir();
    let az_key_file = tmp.join(format!("loom_az_{}.key", uuid::Uuid::new_v4()));
    let vx_key_file = tmp.join(format!("loom_vx_{}.key", uuid::Uuid::new_v4()));
    std::fs::write(&az_key_file, "azure-secret-123").unwrap();
    std::fs::write(&vx_key_file, "vertex-oauth-token").unwrap();

    // Set unique AWS test env vars for SigV4 signing verification
    let ak_var = "LOOM_TEST_BEDROCK_AK";
    let sk_var = "LOOM_TEST_BEDROCK_SK";
    std::env::set_var(ak_var, "AKIAIOSFODNN7EXAMPLE");
    std::env::set_var(sk_var, "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY");

    let mut policy = RoutingPolicy::fallback_default(&bedrock.uri());
    policy.providers.insert(
        "bedrock_prod".into(),
        ProviderConfig {
            kind: ProviderKind::Bedrock,
            base_url: bedrock.uri(),
            api_key_env: None,
            api_key_file: None,
            headers: HashMap::new(),
            pool_max_idle_per_host: Some(8),
            api_version: None,
            region: Some("us-east-1".into()),
            aws_access_key_env: Some(ak_var.into()),
            aws_secret_key_env: Some(sk_var.into()),
            aws_session_token_env: None,
            gcp_project: None,
        },
    );
    policy.providers.insert(
        "azure_prod".into(),
        ProviderConfig {
            kind: ProviderKind::AzureOpenAI,
            base_url: azure.uri(),
            api_key_env: None,
            api_key_file: Some(az_key_file.to_string_lossy().to_string()),
            headers: HashMap::new(),
            pool_max_idle_per_host: Some(8),
            api_version: Some("2024-10-21".into()),
            region: None,
            aws_access_key_env: None,
            aws_secret_key_env: None,
            aws_session_token_env: None,
            gcp_project: None,
        },
    );
    policy.providers.insert(
        "vertex_prod".into(),
        ProviderConfig {
            kind: ProviderKind::VertexAI,
            base_url: vertex.uri(),
            api_key_env: None,
            api_key_file: Some(vx_key_file.to_string_lossy().to_string()),
            headers: HashMap::new(),
            pool_max_idle_per_host: Some(8),
            api_version: None,
            region: Some("us-central1".into()),
            aws_access_key_env: None,
            aws_secret_key_env: None,
            aws_session_token_env: None,
            gcp_project: Some("proj-1".into()),
        },
    );

    // Wire local_small -> Bedrock, local_medium -> Azure, frontier_reasoning -> Vertex AI
    {
        let t = policy.tiers.get_mut("local_small").unwrap();
        t.provider = Some("bedrock_prod".into());
        t.model_id = "anthropic.claude-3-5-haiku".into();
        t.upstream_url = String::new();
    }
    {
        let t = policy.tiers.get_mut("local_medium").unwrap();
        t.provider = Some("azure_prod".into());
        t.model_id = "gpt-4o-mini".into();
        t.upstream_url = String::new();
    }
    {
        let t = policy.tiers.get_mut("frontier_reasoning").unwrap();
        t.provider = Some("vertex_prod".into());
        t.model_id = "gemini-2.5-flash".into();
        t.upstream_url = String::new();
    }

    let cfg = ProxyConfig {
        port: 0,
        brain_url: brain.uri(),
        redis_url: None,
        policy_path: "configs/routing_policy.yaml".to_string(),
        policy,
        allow_test_hooks: false,
        allow_private_upstreams: true,
        embedded_router: false,
        egress_redaction_enabled: false,
        billing_jsonl_path: None,
        internal_auth_token: Some("internal-secret-xyz".to_string()),
        distributed_sync_enabled: false,
        auth: AuthConfig::disabled_local(),
        cors_allowed_origins: vec![],
        max_body_bytes: 4 * 1024 * 1024,
        max_concurrent_requests: 128,
        shutdown_grace_secs: 2,
    };
    let state = ProxyState::from_config(cfg).await;
    let app = build_router(Arc::clone(&state));

    // A) Bedrock via internal-token-authenticated brain decision -> local_small
    let resp_bedrock = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"model": "auto", "messages": [{"role": "user", "content": "Hi Bedrock"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_bedrock.status(), StatusCode::OK);
    let body_b: Value =
        serde_json::from_slice(&resp_bedrock.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        body_b["choices"][0]["message"]["content"],
        "Hello from Bedrock Converse!"
    );
    assert_eq!(body_b["usage"]["prompt_tokens"], 11);

    // B) Azure OpenAI via x-loom-min-tier: local_medium
    let resp_azure = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-min-tier", "local_medium")
                .header("x-loom-cache-bypass", "true")
                .body(Body::from(
                    json!({"model": "auto", "messages": [{"role": "user", "content": "Hi Azure"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_azure.status(), StatusCode::OK);
    let body_a: Value =
        serde_json::from_slice(&resp_azure.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        body_a["choices"][0]["message"]["content"],
        "Hello from Azure!"
    );

    // C) Vertex AI via x-loom-min-tier: frontier_reasoning
    let resp_vertex = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/v1/chat/completions")
                .header("content-type", "application/json")
                .header("x-loom-min-tier", "frontier_reasoning")
                .header("x-loom-cache-bypass", "true")
                .body(Body::from(
                    json!({"model": "auto", "messages": [{"role": "user", "content": "Hi Vertex"}]})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp_vertex.status(), StatusCode::OK);
    let body_v: Value =
        serde_json::from_slice(&resp_vertex.into_body().collect().await.unwrap().to_bytes())
            .unwrap();
    assert_eq!(
        body_v["choices"][0]["message"]["content"],
        "Hello from Vertex AI!"
    );

    let _ = std::fs::remove_file(az_key_file);
    let _ = std::fs::remove_file(vx_key_file);
}
