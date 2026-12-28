use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};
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
    pub soft_budget_usd: Option<f64>,
    pub max_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
    pub rate_limit_tpm: Option<u64>,
    pub cache_namespace: String,
    pub expires_at_epoch_secs: Option<u64>,
    pub revoked: bool,
}

/// Redacted view of a virtual API key safe for admin API responses and console display.
#[derive(Debug, Clone, Serialize)]
pub struct SanitizedKeyView {
    pub key_id: String,
    pub tenant_id: String,
    pub role: KeyRole,
    pub soft_budget_usd: Option<f64>,
    pub max_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
    pub rate_limit_tpm: Option<u64>,
    pub cache_namespace: String,
    pub expires_at_epoch_secs: Option<u64>,
    pub expired: bool,
    pub revoked: bool,
}

#[derive(Debug, Clone)]
pub struct TenantContext {
    pub tenant_id: String,
    pub key_id: String,
    pub role: KeyRole,
    pub allowed_tiers: Option<Vec<String>>,
    pub soft_budget_usd: Option<f64>,
    pub max_budget_usd: Option<f64>,
    pub rate_limit_rpm: Option<u32>,
    pub rate_limit_tpm: Option<u64>,
    pub cache_namespace: String,
}

impl TenantContext {
    pub fn local_default() -> Self {
        Self {
            tenant_id: "local".to_string(),
            key_id: "local-dev".to_string(),
            role: KeyRole::Admin,
            allowed_tiers: None,
            soft_budget_usd: None,
            max_budget_usd: None,
            rate_limit_rpm: None,
            rate_limit_tpm: None,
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

/// Structured audit event for authentication failures and admin mutations (LOOM-SEC-010).
#[derive(Debug, Clone, Serialize)]
pub struct AuditEvent {
    pub timestamp_epoch_secs: u64,
    pub action: String,
    pub actor_key_id: String,
    pub tenant_id: String,
    pub target: String,
    pub outcome: String,
}

#[derive(Debug, Clone)]
pub struct AuthConfig {
    pub mode: AuthMode,
    keys: Arc<RwLock<Vec<VirtualKeyRecord>>>,
    audit_log: Arc<RwLock<Vec<AuditEvent>>>,
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl AuthConfig {
    pub fn disabled_local() -> Self {
        Self {
            mode: AuthMode::DisabledLocal,
            keys: Arc::new(RwLock::new(Vec::new())),
            audit_log: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn required(keys: Vec<VirtualKeyRecord>) -> Self {
        Self {
            mode: AuthMode::Required,
            keys: Arc::new(RwLock::new(keys)),
            audit_log: Arc::new(RwLock::new(Vec::new())),
        }
    }

    pub fn record_audit(
        &self,
        action: &str,
        actor: &str,
        tenant: &str,
        target: &str,
        outcome: &str,
    ) {
        let evt = AuditEvent {
            timestamp_epoch_secs: now_epoch_secs(),
            action: action.to_string(),
            actor_key_id: actor.to_string(),
            tenant_id: tenant.to_string(),
            target: target.to_string(),
            outcome: outcome.to_string(),
        };
        tracing::info!(
            target: "loom_audit",
            action = %evt.action,
            actor = %evt.actor_key_id,
            tenant = %evt.tenant_id,
            audit_target = %evt.target,
            outcome = %evt.outcome,
            "security audit event"
        );
        if let Ok(mut log) = self.audit_log.write() {
            if log.len() >= 1024 {
                log.remove(0);
            }
            log.push(evt);
        }
    }

    pub fn recent_audit_events(&self) -> Vec<AuditEvent> {
        self.audit_log.read().map(|g| g.clone()).unwrap_or_default()
    }

    /// Instantly revokes a virtual API key by `key_id` across all requests (LOOM-SEC-010).
    pub fn revoke_key(&self, key_id: &str, actor_key_id: &str) -> bool {
        let mut found = false;
        if let Ok(mut guard) = self.keys.write() {
            for rec in guard.iter_mut() {
                if rec.key_id == key_id {
                    rec.revoked = true;
                    found = true;
                }
            }
        }
        self.record_audit(
            "key_revoke",
            actor_key_id,
            "admin",
            key_id,
            if found { "revoked" } else { "not_found" },
        );
        found
    }

    /// Zero-downtime dual-active key rotation: inserts new key and optionally sets grace expiry on old key.
    pub fn rotate_key(
        &self,
        old_key_id: Option<&str>,
        grace_window_secs: u64,
        new_record: VirtualKeyRecord,
        actor_key_id: &str,
    ) {
        let new_id = new_record.key_id.clone();
        let tenant = new_record.tenant_id.clone();
        if let Ok(mut guard) = self.keys.write() {
            if let Some(old_id) = old_key_id {
                let expiry = now_epoch_secs().saturating_add(grace_window_secs);
                for rec in guard.iter_mut() {
                    if rec.key_id == old_id {
                        rec.expires_at_epoch_secs = Some(expiry);
                    }
                }
            }
            guard.push(new_record);
        }
        self.record_audit("key_rotate", actor_key_id, &tenant, &new_id, "active");
    }

    /// Returns a redacted metadata view of all registered virtual keys (never exposes secrets or hashes).
    pub fn list_keys_sanitized(&self) -> Vec<SanitizedKeyView> {
        let now = now_epoch_secs();
        let Ok(guard) = self.keys.read() else {
            return Vec::new();
        };
        guard
            .iter()
            .map(|rec| SanitizedKeyView {
                key_id: rec.key_id.clone(),
                tenant_id: rec.tenant_id.clone(),
                role: rec.role,
                soft_budget_usd: rec.soft_budget_usd,
                max_budget_usd: rec.max_budget_usd,
                rate_limit_rpm: rec.rate_limit_rpm,
                rate_limit_tpm: rec.rate_limit_tpm,
                cache_namespace: rec.cache_namespace.clone(),
                expires_at_epoch_secs: rec.expires_at_epoch_secs,
                expired: rec
                    .expires_at_epoch_secs
                    .map(|exp| now >= exp)
                    .unwrap_or(false),
                revoked: rec.revoked,
            })
            .collect()
    }

    /// Returns a cloned VirtualKeyRecord by key_id for persistence synchronization.
    pub fn get_key_record(&self, key_id: &str) -> Option<VirtualKeyRecord> {
        self.keys
            .read()
            .ok()?
            .iter()
            .find(|r| r.key_id == key_id)
            .cloned()
    }

    /// Hydrates persisted virtual keys from SQLite WAL store on startup.
    /// Existing env-loaded keys with the same `key_id` are updated so persisted revocations/rotations survive restarts.
    pub fn hydrate_persisted_keys(&self, records: Vec<VirtualKeyRecord>) {
        if records.is_empty() {
            return;
        }
        if let Ok(mut guard) = self.keys.write() {
            for rec in records {
                if let Some(existing) = guard.iter_mut().find(|k| k.key_id == rec.key_id) {
                    *existing = rec;
                } else {
                    guard.push(rec);
                }
            }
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
                        soft_budget_usd: None,
                        max_budget_usd: None,
                        rate_limit_rpm: None,
                        rate_limit_tpm: None,
                        cache_namespace: "system".to_string(),
                        expires_at_epoch_secs: None,
                        revoked: false,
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

        Self {
            mode,
            keys: Arc::new(RwLock::new(keys)),
            audit_log: Arc::new(RwLock::new(Vec::new())),
        }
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
            self.record_audit("auth", "anonymous", "unknown", "api", "missing_key");
            return Err(Box::new(auth_error_response(
                StatusCode::UNAUTHORIZED,
                "Missing API key. Supply Authorization: Bearer <key> or x-api-key header.",
                "authentication_error",
                "missing_api_key",
            )));
        };

        let candidate_hash = sha256_bytes(token.as_bytes());
        let now = now_epoch_secs();
        let matched: Option<VirtualKeyRecord> = {
            let guard = self.keys.read().expect("auth keys lock");
            let mut found: Option<VirtualKeyRecord> = None;
            for rec in guard.iter() {
                if bool::from(rec.key_sha256.ct_eq(&candidate_hash)) {
                    found = Some(rec.clone());
                }
            }
            found
        };

        let Some(rec) = matched else {
            self.record_audit("auth", "unknown", "unknown", "api", "invalid_key");
            return Err(Box::new(auth_error_response(
                StatusCode::UNAUTHORIZED,
                "Invalid API key.",
                "authentication_error",
                "invalid_api_key",
            )));
        };

        if rec.revoked {
            self.record_audit("auth", &rec.key_id, &rec.tenant_id, "api", "revoked_key");
            return Err(Box::new(auth_error_response(
                StatusCode::UNAUTHORIZED,
                "API key has been revoked.",
                "authentication_error",
                "key_revoked",
            )));
        }

        if let Some(exp) = rec.expires_at_epoch_secs {
            if now >= exp {
                self.record_audit("auth", &rec.key_id, &rec.tenant_id, "api", "expired_key");
                return Err(Box::new(auth_error_response(
                    StatusCode::UNAUTHORIZED,
                    "API key has expired.",
                    "authentication_error",
                    "key_expired",
                )));
            }
        }

        let role_ok = match required_role {
            KeyRole::Inference => matches!(rec.role, KeyRole::Inference | KeyRole::Admin),
            KeyRole::Metrics => matches!(rec.role, KeyRole::Metrics | KeyRole::Admin),
            KeyRole::Admin => matches!(rec.role, KeyRole::Admin),
        };
        if !role_ok {
            self.record_audit(
                "auth",
                &rec.key_id,
                &rec.tenant_id,
                "api",
                "insufficient_role",
            );
            return Err(Box::new(auth_error_response(
                StatusCode::FORBIDDEN,
                "API key does not have permission to access this endpoint.",
                "permission_error",
                "insufficient_role",
            )));
        }

        Ok(TenantContext {
            tenant_id: rec.tenant_id,
            key_id: rec.key_id,
            role: rec.role,
            allowed_tiers: rec.allowed_tiers,
            soft_budget_usd: rec.soft_budget_usd,
            max_budget_usd: rec.max_budget_usd,
            rate_limit_rpm: rec.rate_limit_rpm,
            rate_limit_tpm: rec.rate_limit_tpm,
            cache_namespace: rec.cache_namespace,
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

pub fn parse_secret_or_sha256(raw: &str) -> Option<[u8; 32]> {
    if let Some(hex) = raw.strip_prefix("sha256:") {
        decode_hex_32(hex)
    } else if !raw.is_empty() {
        Some(sha256_bytes(raw.as_bytes()))
    } else {
        None
    }
}

fn parse_key_entry(entry: &str, idx: usize) -> Option<VirtualKeyRecord> {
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
            soft_budget_usd: None,
            max_budget_usd: None,
            rate_limit_rpm: None,
            rate_limit_tpm: None,
            expires_at_epoch_secs: None,
            revoked: false,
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
        soft_budget_usd: None,
        max_budget_usd: None,
        rate_limit_rpm: None,
        rate_limit_tpm: None,
        expires_at_epoch_secs: None,
        revoked: false,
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
            header::HeaderName::from_static("x-loom-min-tier"),
            header::HeaderName::from_static("x-loom-region"),
            header::HeaderName::from_static("x-loom-speculative"),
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
            header::HeaderName::from_static("x-loom-actual-cost-usd"),
            header::HeaderName::from_static("x-loom-decision-cost-usd"),
            header::HeaderName::from_static("x-loom-net-saved-usd"),
            header::HeaderName::from_static("x-loom-cost-status"),
            header::HeaderName::from_static("x-loom-budget-action"),
            header::HeaderName::from_static("x-loom-speculative"),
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
    fn test_constant_time_api_key_auth_rotation_expiry_and_revocation() {
        let keys = vec![
            parse_key_entry("k1:tenant-a:inference:sk-loom-secret-a", 0).unwrap(),
            parse_key_entry("k2:tenant-b:metrics:sk-loom-metrics-b", 1).unwrap(),
            parse_key_entry("k3:ops:admin:sk-loom-admin-c", 2).unwrap(),
        ];
        let cfg = AuthConfig::required(keys);

        let mut hdr_a = HeaderMap::new();
        hdr_a.insert(
            "authorization",
            HeaderValue::from_static("Bearer sk-loom-secret-a"),
        );
        assert!(cfg.authenticate_headers(&hdr_a, KeyRole::Inference).is_ok());

        // Dual-active rotation adds k1-v2 while k1 stays valid during grace window
        let mut new_rec = parse_key_entry("k1-v2:tenant-a:inference:sk-loom-secret-a2", 3).unwrap();
        new_rec.max_budget_usd = Some(10.0);
        cfg.rotate_key(Some("k1"), 300, new_rec, "k3");

        let mut hdr_a2 = HeaderMap::new();
        hdr_a2.insert(
            "authorization",
            HeaderValue::from_static("Bearer sk-loom-secret-a2"),
        );
        assert!(cfg.authenticate_headers(&hdr_a, KeyRole::Inference).is_ok());
        assert!(cfg
            .authenticate_headers(&hdr_a2, KeyRole::Inference)
            .is_ok());

        // Instant revocation blocks k1 immediately
        assert!(cfg.revoke_key("k1", "k3"));
        let err = cfg
            .authenticate_headers(&hdr_a, KeyRole::Inference)
            .unwrap_err();
        assert_eq!(err.status(), StatusCode::UNAUTHORIZED);
        assert!(!cfg.recent_audit_events().is_empty());
    }
}
