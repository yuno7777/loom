//! Opt-in Guardrailed Model Context Protocol (MCP) Tool Gateway (`LOOM-V4-008`).
//!
//! Proxies JSON-RPC `tools/list` and `tools/call` requests to policy-configured MCP servers
//! with mandatory SSRF protection, tenant & tool allowlists, indirect prompt-injection scanning
//! on tool outputs (`egress::screen_tool_outputs`), and secret/PII redaction (`egress::redact_egress_text`).

use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

use crate::auth::KeyRole;
use crate::egress::{redact_egress_text, screen_tool_outputs};
use crate::proxy::state::{openai_error_response, ProxyState};
use crate::security::{redact_secrets, validate_upstream_url};
use crate::types::ChatMessage;

#[derive(Debug, Deserialize)]
pub struct McpToolsListRequest {
    pub server: String,
}

#[derive(Debug, Deserialize)]
pub struct McpToolCallRequest {
    pub server: String,
    pub name: String,
    #[serde(default)]
    pub arguments: Value,
}

fn sanitize_value_strings(v: &mut Value, redactions: &mut usize) {
    match v {
        Value::String(s) => {
            let (cleaned, count) = redact_egress_text(s);
            if count > 0 {
                *s = cleaned;
                *redactions += count;
            }
        }
        Value::Array(arr) => {
            for item in arr {
                sanitize_value_strings(item, redactions);
            }
        }
        Value::Object(map) => {
            for val in map.values_mut() {
                sanitize_value_strings(val, redactions);
            }
        }
        _ => {}
    }
}

pub async fn mcp_tools_list(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<McpToolsListRequest>,
) -> Response {
    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let tenant = match state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };

    let policy = state.current_policy();
    let Some(srv) = policy.mcp_servers.get(&req.server) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            &format!(
                "MCP server '{}' is not configured in routing policy.",
                req.server
            ),
            "invalid_request_error",
            "mcp_server_not_found",
            &request_id,
        );
    };
    if !srv.allowed_tenants.is_empty()
        && !srv
            .allowed_tenants
            .iter()
            .any(|t| t == "*" || t == &tenant.tenant_id)
    {
        return openai_error_response(
            StatusCode::FORBIDDEN,
            "Tenant is not authorized to access this MCP server.",
            "permission_error",
            "mcp_tenant_forbidden",
            &request_id,
        );
    }
    if let Err(err) = validate_upstream_url(&srv.url, state.allow_private_upstreams) {
        return openai_error_response(
            StatusCode::FORBIDDEN,
            &format!("MCP server URL blocked by SSRF policy: {err}"),
            "security_error",
            "ssrf_blocked",
            &request_id,
        );
    }

    let rpc = json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "tools/list",
        "params": {}
    });
    let client = reqwest::Client::new();
    let mut rb = client
        .post(&srv.url)
        .timeout(Duration::from_millis(srv.timeout_ms))
        .json(&rpc);
    if let Some(ref auth_val) = srv.auth_header {
        rb = rb.header("authorization", auth_val);
    }

    match rb.send().await {
        Ok(up) if up.status().is_success() => {
            let mut body: Value = up.json().await.unwrap_or_else(|_| json!({}));
            if !srv.allowed_tools.is_empty() {
                if let Some(tools) = body
                    .pointer_mut("/result/tools")
                    .and_then(|v| v.as_array_mut())
                {
                    tools.retain(|t| {
                        t.get("name")
                            .and_then(|n| n.as_str())
                            .is_some_and(|n| srv.allowed_tools.iter().any(|a| a == "*" || a == n))
                    });
                }
            }
            (StatusCode::OK, Json(body)).into_response()
        }
        Ok(up) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!("MCP server returned HTTP {}", up.status()),
            "upstream_error",
            "mcp_upstream_error",
            &request_id,
        ),
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "MCP server transport error: {}",
                redact_secrets(&e.to_string())
            ),
            "upstream_unavailable",
            "mcp_transport_error",
            &request_id,
        ),
    }
}

pub async fn mcp_tools_call(
    State(state): State<Arc<ProxyState>>,
    headers: HeaderMap,
    Json(req): Json<McpToolCallRequest>,
) -> Response {
    let request_id = headers
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let tenant = match state
        .auth
        .authenticate_headers(&headers, KeyRole::Inference)
    {
        Ok(ctx) => ctx,
        Err(resp) => return *resp,
    };

    let policy = state.current_policy();
    let Some(srv) = policy.mcp_servers.get(&req.server) else {
        return openai_error_response(
            StatusCode::NOT_FOUND,
            &format!(
                "MCP server '{}' is not configured in routing policy.",
                req.server
            ),
            "invalid_request_error",
            "mcp_server_not_found",
            &request_id,
        );
    };
    if !srv.allowed_tenants.is_empty()
        && !srv
            .allowed_tenants
            .iter()
            .any(|t| t == "*" || t == &tenant.tenant_id)
    {
        return openai_error_response(
            StatusCode::FORBIDDEN,
            "Tenant is not authorized to invoke tools on this MCP server.",
            "permission_error",
            "mcp_tenant_forbidden",
            &request_id,
        );
    }
    if !srv.allowed_tools.is_empty()
        && !srv.allowed_tools.iter().any(|t| t == "*" || t == &req.name)
    {
        return openai_error_response(
            StatusCode::FORBIDDEN,
            &format!(
                "Tool '{}' is not allowlisted on MCP server '{}'.",
                req.name, req.server
            ),
            "permission_error",
            "mcp_tool_forbidden",
            &request_id,
        );
    }
    if let Err(err) = validate_upstream_url(&srv.url, state.allow_private_upstreams) {
        return openai_error_response(
            StatusCode::FORBIDDEN,
            &format!("MCP server URL blocked by SSRF policy: {err}"),
            "security_error",
            "ssrf_blocked",
            &request_id,
        );
    }

    let rpc = json!({
        "jsonrpc": "2.0",
        "id": request_id,
        "method": "tools/call",
        "params": {
            "name": req.name,
            "arguments": req.arguments
        }
    });
    let client = reqwest::Client::new();
    let mut rb = client
        .post(&srv.url)
        .timeout(Duration::from_millis(srv.timeout_ms))
        .json(&rpc);
    if let Some(ref auth_val) = srv.auth_header {
        rb = rb.header("authorization", auth_val);
    }

    match rb.send().await {
        Ok(up) if up.status().is_success() => {
            let mut body: Value = up.json().await.unwrap_or_else(|_| json!({}));

            // Mandatory indirect prompt-injection scan on tool output before returning to agent
            let serialized = serde_json::to_string(&body).unwrap_or_default();
            let synthetic_tool_msg = vec![ChatMessage {
                role: "tool".to_string(),
                content: Value::String(serialized),
                name: Some(req.name.clone()),
                tool_call_id: None,
                tool_calls: None,
                extra: serde_json::Map::new(),
            }];
            let (quarantined, _) = screen_tool_outputs(
                &synthetic_tool_msg,
                policy.cascade.injection_probability_threshold,
            );
            if quarantined {
                state.metrics.indirect_tool_injections_total.inc();
                let mut resp = openai_error_response(
                    StatusCode::BAD_REQUEST,
                    "MCP tool output quarantined due to suspected indirect prompt injection.",
                    "security_policy_violation",
                    "mcp_tool_output_quarantined",
                    &request_id,
                );
                resp.headers_mut().insert(
                    HeaderName::from_static("x-loom-tool-quarantine"),
                    HeaderValue::from_static("true"),
                );
                return resp;
            }

            // Mandatory secret/PII redaction on tool response payloads
            let mut redactions = 0usize;
            sanitize_value_strings(&mut body, &mut redactions);
            if redactions > 0 {
                state
                    .metrics
                    .egress_redactions_total
                    .inc_by(redactions as u64);
            }
            let mut resp = (StatusCode::OK, Json(body)).into_response();
            if redactions > 0 {
                resp.headers_mut().insert(
                    HeaderName::from_static("x-loom-egress-redacted"),
                    HeaderValue::from_static("true"),
                );
            }
            resp
        }
        Ok(up) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!("MCP server returned HTTP {}", up.status()),
            "upstream_error",
            "mcp_upstream_error",
            &request_id,
        ),
        Err(e) => openai_error_response(
            StatusCode::BAD_GATEWAY,
            &format!(
                "MCP server transport error: {}",
                redact_secrets(&e.to_string())
            ),
            "upstream_unavailable",
            "mcp_transport_error",
            &request_id,
        ),
    }
}
