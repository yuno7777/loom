use axum::extract::State;
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

use crate::auth::{parse_secret_or_sha256, KeyRole, VirtualKeyRecord};
use crate::config::RoutingPolicy;
use crate::edge_guard::screen_messages;
use crate::types::ChatCompletionRequest;

use super::state::{openai_error_response, ProxyState};

pub async fn healthz(State(state): State<Arc<ProxyState>>) -> impl IntoResponse {
    let redis_ok = state.cache.ping().await;
    let breakers = state.circuit_breakers.snapshot();
    Json(json!({
        "status": "ok",
        "redis_connected": redis_ok,
        "draining": state.is_draining(),
        "active_requests": state.task_tracker.active(),
        "circuit_breakers": breakers,
    }))
}

pub async fn readyz(State(state): State<Arc<ProxyState>>) -> Response {
    if state.is_draining() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "draining",
                "active_requests": state.task_tracker.active(),
            })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "status": "ready",
            "redis_connected": state.cache.ping().await,
        })),
    )
        .into_response()
}

pub async fn metrics_handler(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let body = state.metrics.render_prometheus();
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// `GET /v1/models` returning OpenAI ListModels JSON with virtual `"auto"` alias + tier models (LOOM-PROVIDER-005).

#[derive(Deserialize)]
pub struct RevokeKeyRequest {
    pub key_id: String,
}

#[derive(Deserialize)]
pub struct RotateKeyRequest {
    pub old_key_id: Option<String>,
    pub grace_window_secs: Option<u64>,
    pub new_key_id: String,
    pub tenant_id: String,
    pub role: Option<KeyRole>,
    pub secret_or_sha256: String,
    pub max_budget_usd: Option<f64>,
    pub soft_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
}

pub async fn admin_list_keys(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let keys = state.auth.list_keys_sanitized();
    (
        StatusCode::OK,
        Json(json!({
            "store_enabled": state.store.is_enabled(),
            "auth_mode": state.auth.mode,
            "keys": keys,
        })),
    )
        .into_response()
}

pub async fn admin_policy_history(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let revisions = state.store.list_policy_revisions(50);
    (
        StatusCode::OK,
        Json(json!({
            "store_enabled": state.store.is_enabled(),
            "revisions": revisions,
        })),
    )
        .into_response()
}

pub async fn admin_revoke_key(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<RevokeKeyRequest>,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    let revoked = state.auth.revoke_key(&req.key_id, &admin.key_id);
    let _ = state.store.mark_key_revoked(&req.key_id);
    if let Some(rec) = state.auth.get_key_record(&req.key_id) {
        let _ = state.store.upsert_virtual_key(&rec);
    }
    state.store.record_audit_event(
        &admin.key_id,
        "key_revoke",
        &req.key_id,
        if revoked { "revoked" } else { "not_found" },
    );
    if revoked && state.distributed_sync.is_enabled() {
        let _ = state
            .distributed_sync
            .publish_revoked_key(&req.key_id)
            .await;
    }
    (
        StatusCode::OK,
        Json(json!({"key_id": req.key_id, "revoked": revoked})),
    )
        .into_response()
}

pub async fn admin_rotate_key(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<RotateKeyRequest>,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    let Some(digest) = parse_secret_or_sha256(&req.secret_or_sha256) else {
        return openai_error_response(
            StatusCode::BAD_REQUEST,
            "Invalid secret or sha256:<64-hex> digest.",
            "invalid_request_error",
            "invalid_key_material",
            "admin-rotate",
        );
    };
    let rec = VirtualKeyRecord {
        key_id: req.new_key_id.clone(),
        cache_namespace: req.tenant_id.clone(),
        tenant_id: req.tenant_id,
        role: req.role.unwrap_or(KeyRole::Inference),
        key_sha256: digest,
        allowed_tiers: None,
        soft_budget_usd: req.soft_budget_usd,
        max_budget_usd: req.max_budget_usd,
        rate_limit_rpm: req.rate_limit_rpm,
        rate_limit_tpm: None,
        expires_at_epoch_secs: None,
        revoked: false,
    };
    let _ = state.store.upsert_virtual_key(&rec);
    state.auth.rotate_key(
        req.old_key_id.as_deref(),
        req.grace_window_secs.unwrap_or(300),
        rec,
        &admin.key_id,
    );
    if let Some(ref old_id) = req.old_key_id {
        if let Some(old_rec) = state.auth.get_key_record(old_id) {
            let _ = state.store.upsert_virtual_key(&old_rec);
        }
    }
    state
        .store
        .record_audit_event(&admin.key_id, "key_rotate", &req.new_key_id, "active");
    (
        StatusCode::OK,
        Json(json!({"status": "rotated", "new_key_id": req.new_key_id})),
    )
        .into_response()
}

pub async fn admin_audit_log(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let events = state.auth.recent_audit_events();
    let persisted_events = state.store.list_audit_events(100);
    (
        StatusCode::OK,
        Json(json!({
            "events": events,
            "persisted_events": persisted_events,
            "store_enabled": state.store.is_enabled(),
        })),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
pub struct ReloadPolicyRequest {
    pub yaml: Option<String>,
}

/// `POST /admin/reload` atomically swaps routing policy & provider registry via ArcSwap (LOOM-RUST-011).
pub async fn admin_reload_policy(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    let req: ReloadPolicyRequest = if body.is_empty() {
        ReloadPolicyRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                return openai_error_response(
                    StatusCode::BAD_REQUEST,
                    &format!("Invalid reload payload: {e}"),
                    "invalid_request_error",
                    "invalid_json",
                    "admin-reload",
                );
            }
        }
    };
    let (res, yaml_snapshot) = match req.yaml {
        Some(ref y) => (state.reload_policy_from_yaml(y), Some(y.clone())),
        None => {
            let disk_yaml = std::fs::read_to_string(&state.policy_path).ok();
            (state.reload_policy_from_disk(), disk_yaml)
        }
    };
    match res {
        Ok(version) => {
            if let Some(ref y) = yaml_snapshot {
                state
                    .store
                    .record_policy_revision(&version, &admin.key_id, y);
            }
            state
                .store
                .record_audit_event(&admin.key_id, "policy_reload", &version, "reloaded");
            (
                StatusCode::OK,
                Json(json!({
                    "status": "reloaded",
                    "version": version,
                    "reload_count": state.metrics.config_reloads_total.get(),
                })),
            )
                .into_response()
        }
        Err(err) => {
            state
                .store
                .record_audit_event(&admin.key_id, "policy_reload", "invalid", "rejected");
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({"status": "rejected", "error": err})),
            )
                .into_response()
        }
    }
}

/// `GET /admin/policy` returns the active redacted routing policy for the Operations Console (LOOM-UI-002).
pub async fn admin_policy(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let policy = state.current_policy();
    (
        StatusCode::OK,
        Json(json!({
            "version": policy.version,
            "baseline_tier": policy.baseline_tier,
            "cascade": policy.cascade,
            "cache": policy.cache,
            "circuit_breaker": policy.circuit_breaker,
            "timeouts": policy.timeouts,
            "retry": policy.retry,
            "tiers": policy.tiers,
            "providers": policy.providers.iter().map(|(k, v)| (k.clone(), json!({
                "kind": v.kind,
                "base_url": v.base_url,
                "has_api_key": v.api_key_env.is_some() || v.api_key_file.is_some(),
                "pool_max_idle_per_host": v.pool_max_idle_per_host
            }))).collect::<serde_json::Map<String, Value>>(),
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
pub struct PolicyValidateRequest {
    pub yaml: String,
}

/// `POST /admin/policy/validate` validates YAML routing policies without mutating live traffic (LOOM-UI-004).
pub async fn admin_policy_validate(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<PolicyValidateRequest>,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    match RoutingPolicy::from_yaml_str(&req.yaml) {
        Ok(p) => (
            StatusCode::OK,
            Json(json!({
                "valid": true,
                "version": p.version,
                "tier_count": p.tiers.len(),
                "provider_count": p.providers.len(),
                "errors": []
            })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::OK,
            Json(json!({
                "valid": false,
                "errors": [e.to_string()]
            })),
        )
            .into_response(),
    }
}

/// `GET /admin/providers/health` exposes live endpoint pool EWMA TTFT, GPU saturation, and circuit states (LOOM-UI-002, LOOM-UI-004).
pub async fn admin_providers_health(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let policy = state.current_policy();
    let providers = state.current_providers();
    let breakers = state.circuit_breakers.snapshot();
    let mut pools = Vec::new();
    let mut tier_names: Vec<&String> = policy.tiers.keys().collect();
    tier_names.sort();
    for tier in tier_names {
        let eps = providers.endpoints_for_tier(tier);
        let cb_state = match breakers.get(tier).copied() {
            Some(crate::circuit_breaker::CircuitStateLabel::Open) => "open",
            Some(crate::circuit_breaker::CircuitStateLabel::HalfOpen) => "half_open",
            _ => "closed",
        };
        for ep in eps {
            pools.push(json!({
                "tier": tier,
                "url": ep.url,
                "provider": ep.provider_name,
                "region": ep.region,
                "circuit_state": cb_state,
                "ewma_ttft_ms": (ep.ewma_ttft_ms() * 100.0).round() / 100.0,
                "inflight": ep.inflight_count(),
                "cooled_down": ep.is_cooled_down(),
                "gpu_kv_cache_usage": ep.gpu_kv_cache_usage_ratio(),
                "gpu_waiting_requests": ep.gpu_waiting_requests(),
                "gpu_saturated": ep.is_gpu_saturated(),
                "discovered_models": ep.discovered_models(),
            }));
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "redis_connected": state.cache.ping().await,
            "l1_weighted_bytes": state.cache.l1_weighted_size(),
            "cache_hits_total": state.metrics.cache_hits_total.get(),
            "l1_cache_hits_total": state.metrics.l1_cache_hits_total.get(),
            "cache_misses_total": state.metrics.cache_misses_total.get(),
            "prefix_cache_hits_total": state.metrics.prefix_cache_hits_total.get(),
            "singleflight_coalesced_total": state.metrics.singleflight_coalesced_total.get(),
            "kv_affinity_hits_total": state.metrics.kv_affinity_hits_total.get(),
            "actual_spend_usd_total": state.metrics.actual_spend_usd_total.get(),
            "net_cost_saved_usd_total": state.metrics.net_cost_saved_usd_total.get(),
            "decision_plane_cost_usd_total": state.metrics.decision_plane_cost_usd_total.get(),
            "retry_wasted_usd_total": state.metrics.retry_wasted_usd_total.get(),
            "endpoints": pools,
        })),
    )
        .into_response()
}

/// `GET /admin/traces` returns recent structured request traces & billing events (LOOM-UI-002).
pub async fn admin_traces(State(state): State<Arc<ProxyState>>, headers: HeaderMap) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let traces = state.billing_sink.recent(100);
    (StatusCode::OK, Json(json!({"traces": traces}))).into_response()
}

#[derive(Deserialize)]
pub struct CachePurgeRequest {
    pub tenant_id: String,
}

/// `POST /admin/cache/purge` performs O(1) instant logical invalidation of a tenant's cache namespace (LOOM-CACHE-010).
pub async fn admin_cache_purge(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<CachePurgeRequest>,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        return *resp;
    }
    let new_epoch = state.cache.purge_tenant_epoch(&req.tenant_id).await;
    (
        StatusCode::OK,
        Json(json!({
            "status": "purged",
            "tenant_id": req.tenant_id,
            "new_epoch": new_epoch,
        })),
    )
        .into_response()
}

/// `POST /admin/decide/explain` dry-run routing explanation with projected cost across all tiers and zero upstream LLM spend (LOOM-UI-005).
pub async fn admin_decide_explain(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<ChatCompletionRequest>,
) -> Response {
    if let Err(resp) = state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        return *resp;
    }
    let policy = state.current_policy();
    let prompt_tokens = req.estimate_prompt_tokens();
    let est_output = req.max_completion_tokens.or(req.max_tokens).unwrap_or(256) as u64;
    let edge = screen_messages(
        &req.messages,
        policy.cascade.injection_probability_threshold,
    );
    let embedded =
        crate::fast_router::decide_embedded(&req, policy.cascade.injection_probability_threshold);
    let cancel_token = tokio_util::sync::CancellationToken::new();
    let brain_decision = if state.embedded_router {
        embedded.clone()
    } else {
        state
            .router_client
            .decide(
                &req,
                "dry-run-explain",
                None,
                false,
                Duration::from_millis(policy.cascade.brain_timeout_ms),
                &cancel_token,
            )
            .await
            .unwrap_or_else(|_| embedded.clone())
    };
    let mut tier_projections = Vec::new();
    let mut tier_names: Vec<&String> = policy.tiers.keys().collect();
    tier_names.sort();
    for tname in tier_names {
        if let Some(tcfg) = policy.tiers.get(tname) {
            tier_projections.push(json!({
                "tier": tname,
                "model_id": tcfg.model_id,
                "projected_usd": (tcfg.compute_cost_usd(prompt_tokens, est_output) * 1_000_000.0).round() / 1_000_000.0,
                "context_window": tcfg.context_window,
            }));
        }
    }
    (
        StatusCode::OK,
        Json(json!({
            "dry_run": true,
            "estimated_prompt_tokens": prompt_tokens,
            "estimated_completion_tokens": est_output,
            "edge_guard": {
                "suspicious": edge.suspicious,
                "probability": edge.probability,
                "signal": edge.matched_signal,
            },
            "selected_tier": brain_decision.tier,
            "decision_source": brain_decision.decision_source,
            "confidence": brain_decision.confidence,
            "blocked": brain_decision.blocked,
            "escalation_reason": brain_decision.escalation_reason,
            "embedded_stage1_tier": embedded.tier,
            "embedded_stage1_confidence": embedded.confidence,
            "tier_projections": tier_projections,
        })),
    )
        .into_response()
}

pub async fn admin_research_stats(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    match state.router_client.fetch_research_stats().await {
        Some(stats) => (StatusCode::OK, Json(stats)).into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "status": "unavailable",
                "error": "loom_brain /v1/research/stats unreachable"
            })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct UpdateRouterWeightsRequest {
    pub tenant_id: Option<String>,
    pub weights: Value,
}

/// `GET /admin/router/weights` returns active global & per-tenant INT8 student metadata (`LOOM-V4-012`).
pub async fn admin_get_router_weights(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(resp) = state.auth.authenticate_headers(&headers, KeyRole::Metrics) {
        return *resp;
    }
    let students = crate::fast_router::list_student_metadata();
    (StatusCode::OK, Json(json!({ "students": students }))).into_response()
}

/// `POST /admin/router/weights` validates and atomically hot-swaps embedded INT8 routing student weights
/// globally or for a specific tenant via lock-free `ArcSwap` / `DashMap` (`LOOM-V4-012`).
pub async fn admin_update_router_weights(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<UpdateRouterWeightsRequest>,
) -> Response {
    let admin = match state.auth.authenticate_headers(&headers, KeyRole::Admin) {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };
    match crate::fast_router::hot_swap_student_weights(req.tenant_id.as_deref(), &req.weights) {
        Ok(meta) => {
            state.auth.record_audit(
                "router_weights_swap",
                &admin.key_id,
                &admin.tenant_id,
                &meta.scope,
                "active",
            );
            state.store.record_audit_event(
                &admin.key_id,
                "router_weights_swap",
                &meta.scope,
                "active",
            );
            (
                StatusCode::OK,
                Json(json!({
                    "status": "swapped",
                    "student": meta,
                })),
            )
                .into_response()
        }
        Err(err) => (
            StatusCode::UNPROCESSABLE_ENTITY,
            Json(json!({
                "status": "rejected",
                "error": err,
            })),
        )
            .into_response(),
    }
}
