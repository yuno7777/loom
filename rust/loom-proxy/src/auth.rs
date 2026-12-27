use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tower_http::cors::{AllowOrigin, CorsLayer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    Required,
    DisabledLocal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyRole {
    Inference,
    Metrics,
    Admin,
}

#[derive(Debug, Clone)]
pub struct VirtualKeyRecord {
    pub key_id: String,
    pub tenant_id: String,
    pub role: KeyRole,
    pub key_sha256: [u8; 32],
    pub allowed_tiers: Option<Vec<String>>,
    pub max_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
    pub cache_namespace: String,
}

#[derive(Debug, Clone)]
pub struct TenantContext {
    pub tenant_id: String,
    pub key_id: String,
    pub role: KeyRole,
    pub allowed_tiers: Option<Vec<String>>,
    pub max_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
    pub cache_namespace: String,
}

impl TenantContext {
    pub fn local_default() -> Self {
        Self {
            tenant_id: "local".to_string(),
            key_id: "local-dev".to_string(),
            role: KeyRole::Admin,
            allowed_tiers: None,
            max_budget_usd: None,
            rate_limit_rpm: None,
            cache_namespace: "local".to_string(),
        }
    }

    pub fn allows_tier(&self, tier: &str) -> bool {
        match &self.allowed_tiers {
            None => true,
            Some(tiers) => tiers.iter().any(|t| t == tier),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub mode: AuthMode,
    pub keys: Vec<VirtualKeyRecord>,
}

impl AuthConfig {
    pub fn disabled_local() -> Self {
        Self {
            mode: AuthMode::DisabledLocal,
            keys: Vec::new(),
        }
    }

    pub fn required(keys: Vec<VirtualKeyRecord>) -> Self {
        Self {
            mode: AuthMode::Required,
            keys,
        }
    }

    /// Loads authentication settings from `LOOM_AUTH_MODE`, `LOOM_API_KEYS`, and `LOOM_METRICS_TOKEN`.
    ///
    /// `LOOM_API_KEYS` accepts comma-separated entries in either form:
    /// - `<raw_or_sha256_key>` (defaults to `tenant=default`, `role=inference`)
    /// - `<key_id>:<tenant_id>:<role>:<raw_or_sha256_key>`
    ///
    /// Where `<raw_or_sha256_key>` may be `sha256:<64-hex>` or a raw secret hashed immediately on load.
    pub fn from_env() -> Self {
        let mut keys = Vec::new();
        if let Ok(raw_list) = std::env::var("LOOM_API_KEYS") {
            for (idx, part) in raw_list.split(',').enumerate() {
                let trimmed = part.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(rec) = parse_key_entry(trimmed, idx) {
                    keys.push(rec);
                }
            }
        }
        if let Ok(metrics_tok) = std::env::var("LOOM_METRICS_TOKEN") {
            let trimmed = metrics_tok.trim();
            if !trimmed.is_empty() {
                if let Some(digest) = parse_secret_or_sha256(trimmed) {
                    keys.push(VirtualKeyRecord {
                        key_id: "metrics-scrape".to_string(),
                        tenant_id: "system".to_string(),
                        role: KeyRole::Metrics,
                        key_sha256: digest,
                        allowed_tiers: None,
                        max_budget_usd: None,
                        rate_limit_rpm: None,
                        cache_namespace: "system".to_string(),
                    });
                }
            }
        }

        let explicit_mode = std::env::var("LOOM_AUTH_MODE")
            .ok()
            .map(|s| s.trim().to_ascii_lowercase());

        let mode = match explicit_mode.as_deref() {
            Some("required") | Some("strict") | Some("enabled") => AuthMode::Required,
            Some("disabled_local") | Some("disabled") | Some("none") => AuthMode::DisabledLocal,
            _ => {
                if !keys.is_empty() {
                    AuthMode::Required
                } else {
                    AuthMode::DisabledLocal
                }
            }
        };

        if mode == AuthMode::DisabledLocal {
            tracing::warn!(
                "LOOM_AUTH_MODE=disabled_local: gateway authentication is DISABLED (for local development only). Set LOOM_AUTH_MODE=required and LOOM_API_KEYS in production."
            );
        }

        Self { mode, keys }
    }

    pub fn authenticate_headers(
        &self,
        headers: &HeaderMap,
        required_role: KeyRole,
    ) -> Result<TenantContext, Box<Response>> {
        if self.mode == AuthMode::DisabledLocal {
            return Ok(TenantContext::local_default());
        }

        let Some(token) = extract_bearer_or_api_key(headers) else {
            return Err(Box::new(auth_error_response(
                StatusCode::UNAUTHORIZED,
                "Missing API key. Supply Authorization: Bearer <key> or x-api-key header.",
                "authentication_error",
                "missing_api_key",
            )));
        };

        let candidate_hash = sha256_bytes(token.as_bytes());
        // Always scan all keys in constant time to avoid leaking key-index timing.
        let mut matched: Option<&VirtualKeyRecord> = None;
        for rec in &self.keys {
            if bool::from(rec.key_sha256.ct_eq(&candidate_hash)) {
                matched = Some(rec);
            }
        }

        let Some(rec) = matched else {
            return Err(Box::new(auth_error_response(
                StatusCode::UNAUTHORIZED,
                "Invalid API key.",
                "authentication_error",
                "invalid_api_key",
            )));
        };

        let role_ok = match required_role {
            KeyRole::Inference => matches!(rec.role, KeyRole::Inference | KeyRole::Admin),
            KeyRole::Metrics => matches!(rec.role, KeyRole::Metrics | KeyRole::Admin),
            KeyRole::Admin => matches!(rec.role, KeyRole::Admin),
        };
        if !role_ok {
            return Err(Box::new(auth_error_response(
                StatusCode::FORBIDDEN,
                "API key does not have permission to access this endpoint.",
                "permission_error",
                "insufficient_role",
            )));
        }

        Ok(TenantContext {
            tenant_id: rec.tenant_id.clone(),
            key_id: rec.key_id.clone(),
            role: rec.role,
            allowed_tiers: rec.allowed_tiers.clone(),
            max_budget_usd: rec.max_budget_usd,
            rate_limit_rpm: rec.rate_limit_rpm,
            cache_namespace: rec.cache_namespace.clone(),
        })
    }
}

pub fn sha256_bytes(input: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(input);
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

pub fn decode_hex_32(hex_str: &str) -> Option<[u8; 32]> {
    let s = hex_str.trim();
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let bytes = s.as_bytes();
    for i in 0..32 {
        let hi = (bytes[i * 2] as char).to_digit(16)?;
        let lo = (bytes[i * 2 + 1] as char).to_digit(16)?;
        out[i] = ((hi << 4) | lo) as u8;
    }
    Some(out)
}

fn parse_secret_or_sha256(raw: &str) -> Option<[u8; 32]> {
    if let Some(hex) = raw.strip_prefix("sha256:") {
        decode_hex_32(hex)
    } else if !raw.is_empty() {
        Some(sha256_bytes(raw.as_bytes()))
    } else {
        None
    }
}

fn parse_key_entry(entry: &str, idx: usize) -> Option<VirtualKeyRecord> {
    // Support `<key_id>:<tenant_id>:<role>:<secret_or_sha256:...>`
    let parts: Vec<&str> = entry.splitn(4, ':').collect();
    if parts.len() == 4 && !parts[0].eq_ignore_ascii_case("sha256") {
        let key_id = parts[0].trim().to_string();
        let tenant_id = parts[1].trim().to_string();
        let role = match parts[2].trim().to_ascii_lowercase().as_str() {
            "admin" => KeyRole::Admin,
            "metrics" => KeyRole::Metrics,
            _ => KeyRole::Inference,
        };
        let digest = parse_secret_or_sha256(parts[3].trim())?;
        return Some(VirtualKeyRecord {
            key_id,
            cache_namespace: tenant_id.clone(),
            tenant_id,
            role,
            key_sha256: digest,
            allowed_tiers: None,
            max_budget_usd: None,
            rate_limit_rpm: None,
        });
    }

    let digest = parse_secret_or_sha256(entry)?;
    let tenant_id = format!("tenant_{idx}");
    Some(VirtualKeyRecord {
        key_id: format!("key_{idx}"),
        cache_namespace: tenant_id.clone(),
        tenant_id,
        role: KeyRole::Inference,
        key_sha256: digest,
        allowed_tiers: None,
        max_budget_usd: None,
        rate_limit_rpm: None,
    })
}

pub fn extract_bearer_or_api_key(headers: &HeaderMap) -> Option<&str> {
    if let Some(auth) = headers.get("authorization").and_then(|v| v.to_str().ok()) {
        let trimmed = auth.trim();
        if let Some(rest) = trimmed
            .strip_prefix("Bearer ")
            .or_else(|| trimmed.strip_prefix("bearer "))
        {
            let tok = rest.trim();
            if !tok.is_empty() {
                return Some(tok);
            }
        }
    }
    if let Some(key) = headers.get("x-api-key").and_then(|v| v.to_str().ok()) {
        let tok = key.trim();
        if !tok.is_empty() {
            return Some(tok);
        }
    }
    None
}

fn auth_error_response(status: StatusCode, message: &str, err_type: &str, code: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": message,
                "type": err_type,
                "param": null,
                "code": code
            }
        })),
    )
        .into_response()
}

/// Builds a restrictive CORS layer from `LOOM_CORS_ALLOWED_ORIGINS` (default: localhost dev origins).
pub fn build_cors_layer(allowed_origins: &[String]) -> CorsLayer {
    use axum::http::{header, Method};

    let parsed: Vec<HeaderValue> = allowed_origins
        .iter()
        .filter_map(|o| HeaderValue::from_str(o.trim()).ok())
        .collect();

    let base = CorsLayer::new()
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            header::HeaderName::from_static("x-api-key"),
            header::HeaderName::from_static("x-request-id"),
            header::HeaderName::from_static("x-loom-session-id"),
            header::HeaderName::from_static("x-loom-cache-bypass"),
            header::HeaderName::from_static("x-loom-cache-stochastic"),
            header::HeaderName::from_static("x-loom-test-force-low-confidence"),
            header::HeaderName::from_static("x-mock-force-status"),
            header::HeaderName::from_static("x-mock-force-tier"),
        ])
        .expose_headers([
            header::HeaderName::from_static("x-request-id"),
            header::HeaderName::from_static("x-loom-cache"),
            header::HeaderName::from_static("x-loom-tier"),
            header::HeaderName::from_static("x-loom-decision-source"),
            header::HeaderName::from_static("x-loom-latency-ms"),
            header::HeaderName::from_static("x-loom-cost-saved-usd"),
            header::HeaderName::from_static("x-loom-cost-status"),
        ]);

    if parsed.is_empty() {
        base
    } else {
        base.allow_origin(AllowOrigin::list(parsed))
    }
}

pub fn default_cors_origins() -> Vec<String> {
    vec![
        "http://localhost:5173".to_string(),
        "http://127.0.0.1:5173".to_string(),
        "http://localhost:3000".to_string(),
        "http://127.0.0.1:3000".to_string(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_constant_time_api_key_auth_and_roles() {
        let keys = vec![
            parse_key_entry("k1:tenant-a:inference:sk-loom-secret-a", 0).unwrap(),
            parse_key_entry("k2:tenant-b:metrics:sk-loom-metrics-b", 1).unwrap(),
            parse_key_entry("k3:ops:admin:sk-loom-admin-c", 2).unwrap(),
        ];
        let cfg = AuthConfig::required(keys);

        // Missing header -> 401
        let empty = HeaderMap::new();
        assert!(cfg
            .authenticate_headers(&empty, KeyRole::Inference)
            .is_err());

        // Invalid key -> 401
        let mut bad = HeaderMap::new();
        bad.insert("authorization", HeaderValue::from_static("Bearer sk-wrong"));
        assert!(cfg.authenticate_headers(&bad, KeyRole::Inference).is_err());

        // Valid inference key resolves tenant-a
        let mut hdr_a = HeaderMap::new();
        hdr_a.insert(
            "authorization",
            HeaderValue::from_static("Bearer sk-loom-secret-a"),
        );
        let ctx_a = cfg
            .authenticate_headers(&hdr_a, KeyRole::Inference)
            .unwrap();
        assert_eq!(ctx_a.tenant_id, "tenant-a");
        assert_eq!(ctx_a.key_id, "k1");

        // Inference key rejected from Metrics endpoint -> 403
        let err_metrics = cfg
            .authenticate_headers(&hdr_a, KeyRole::Metrics)
            .unwrap_err();
        assert_eq!(err_metrics.status(), StatusCode::FORBIDDEN);

        // Admin key accepted on both Inference and Metrics
        let mut hdr_admin = HeaderMap::new();
        hdr_admin.insert("x-api-key", HeaderValue::from_static("sk-loom-admin-c"));
        assert!(cfg
            .authenticate_headers(&hdr_admin, KeyRole::Metrics)
            .is_ok());
        assert!(cfg
            .authenticate_headers(&hdr_admin, KeyRole::Inference)
            .is_ok());
    }
}
