//! Optional SQLite WAL Control-Plane Persistence (`LOOM-V4-010`).
//!
//! Disabled by default (preserving Loom's zero-DB stateless startup). When `LOOM_STATE_DB_PATH`
//! is configured, durably persists:
//! - Virtual API keys (SHA-256 hash only — NEVER plaintext secrets), role, budgets, RPM/TPM limits,
//!   expiry, and revocation state across restarts.
//! - Routing policy YAML revision history (`GET /admin/policy/history`).
//! - Searchable security & admin audit events.

use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::auth::{KeyRole, VirtualKeyRecord};

fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn role_to_str(role: KeyRole) -> &'static str {
    match role {
        KeyRole::Inference => "inference",
        KeyRole::Metrics => "metrics",
        KeyRole::Admin => "admin",
    }
}

fn str_to_role(s: &str) -> KeyRole {
    match s {
        "admin" => KeyRole::Admin,
        "metrics" => KeyRole::Metrics,
        _ => KeyRole::Inference,
    }
}

fn hex_encode_32(bytes: &[u8; 32]) -> String {
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn hex_decode_32(hex: &str) -> Option<[u8; 32]> {
    crate::auth::decode_hex_32(hex)
}

#[derive(Debug, Clone, Serialize)]
pub struct PolicyRevisionRecord {
    pub id: i64,
    pub version: String,
    pub actor: String,
    pub created_at_unix: i64,
    pub yaml_preview: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct StoredAuditRecord {
    pub id: i64,
    pub timestamp_unix: i64,
    pub actor: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
}

#[derive(Clone, Default)]
pub struct ControlPlaneStore {
    conn: Option<Arc<Mutex<Connection>>>,
}

impl ControlPlaneStore {
    pub fn disabled() -> Self {
        Self { conn: None }
    }

    pub fn from_env() -> Self {
        match std::env::var("LOOM_STATE_DB_PATH")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
        {
            Some(path) => match Self::open(&path) {
                Ok(store) => {
                    tracing::info!(path = %path, "SQLite WAL control-plane store enabled");
                    store
                }
                Err(e) => {
                    tracing::error!(path = %path, error = %e, "Failed opening SQLite state DB; falling back to in-memory control plane");
                    Self::disabled()
                }
            },
            None => Self::disabled(),
        }
    }

    pub fn open(path: impl AsRef<Path>) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| format!("sqlite open error: {e}"))?;
        conn.execute_batch(
            "
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS virtual_keys (
                key_id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                role TEXT NOT NULL,
                key_sha256 TEXT NOT NULL,
                soft_budget_usd REAL,
                max_budget_usd REAL,
                rate_limit_rpm INTEGER,
                rate_limit_tpm INTEGER,
                cache_namespace TEXT NOT NULL,
                expires_at_epoch_secs INTEGER,
                revoked INTEGER NOT NULL DEFAULT 0,
                updated_at_unix INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS policy_revisions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                version TEXT NOT NULL,
                actor TEXT NOT NULL,
                yaml_body TEXT NOT NULL,
                created_at_unix INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS audit_events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                timestamp_unix INTEGER NOT NULL,
                actor TEXT NOT NULL,
                action TEXT NOT NULL,
                target TEXT NOT NULL,
                outcome TEXT NOT NULL
            );
            ",
        )
        .map_err(|e| format!("sqlite schema init error: {e}"))?;
        Ok(Self {
            conn: Some(Arc::new(Mutex::new(conn))),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.conn.is_some()
    }

    pub fn upsert_virtual_key(&self, rec: &VirtualKeyRecord) -> Result<(), String> {
        let Some(ref lock) = self.conn else {
            return Ok(());
        };
        let conn = lock.lock().map_err(|e| format!("mutex poisoned: {e}"))?;
        conn.execute(
            "INSERT INTO virtual_keys (
                key_id, tenant_id, role, key_sha256, soft_budget_usd, max_budget_usd,
                rate_limit_rpm, rate_limit_tpm, cache_namespace, expires_at_epoch_secs,
                revoked, updated_at_unix
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
            ON CONFLICT(key_id) DO UPDATE SET
                tenant_id = excluded.tenant_id,
                role = excluded.role,
                key_sha256 = excluded.key_sha256,
                soft_budget_usd = excluded.soft_budget_usd,
                max_budget_usd = excluded.max_budget_usd,
                rate_limit_rpm = excluded.rate_limit_rpm,
                rate_limit_tpm = excluded.rate_limit_tpm,
                cache_namespace = excluded.cache_namespace,
                expires_at_epoch_secs = excluded.expires_at_epoch_secs,
                revoked = excluded.revoked,
                updated_at_unix = excluded.updated_at_unix",
            params![
                rec.key_id,
                rec.tenant_id,
                role_to_str(rec.role),
                hex_encode_32(&rec.key_sha256),
                rec.soft_budget_usd,
                rec.max_budget_usd,
                rec.rate_limit_rpm.map(|v| v as i64),
                rec.rate_limit_tpm.map(|v| v as i64),
                rec.cache_namespace,
                rec.expires_at_epoch_secs.map(|v| v as i64),
                if rec.revoked { 1i64 } else { 0i64 },
                now_unix_secs(),
            ],
        )
        .map_err(|e| format!("sqlite upsert key failed: {e}"))?;
        Ok(())
    }

    pub fn mark_key_revoked(&self, key_id: &str) -> Result<bool, String> {
        let Some(ref lock) = self.conn else {
            return Ok(false);
        };
        let conn = lock.lock().map_err(|e| format!("mutex poisoned: {e}"))?;
        let changed = conn
            .execute(
                "UPDATE virtual_keys SET revoked = 1, updated_at_unix = ?2 WHERE key_id = ?1",
                params![key_id, now_unix_secs()],
            )
            .map_err(|e| format!("sqlite revoke key failed: {e}"))?;
        Ok(changed > 0)
    }

    pub fn load_virtual_keys(&self) -> Vec<VirtualKeyRecord> {
        let Some(ref lock) = self.conn else {
            return Vec::new();
        };
        let Ok(conn) = lock.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT key_id, tenant_id, role, key_sha256, soft_budget_usd, max_budget_usd,
                    rate_limit_rpm, rate_limit_tpm, cache_namespace, expires_at_epoch_secs, revoked
             FROM virtual_keys",
        ) else {
            return Vec::new();
        };
        let rows = stmt.query_map([], |row| {
            let key_id: String = row.get(0)?;
            let tenant_id: String = row.get(1)?;
            let role_s: String = row.get(2)?;
            let hash_hex: String = row.get(3)?;
            let soft_budget_usd: Option<f64> = row.get(4)?;
            let max_budget_usd: Option<f64> = row.get(5)?;
            let rpm: Option<i64> = row.get(6)?;
            let tpm: Option<i64> = row.get(7)?;
            let cache_ns: String = row.get(8)?;
            let exp: Option<i64> = row.get(9)?;
            let revoked_i: i64 = row.get(10)?;
            Ok((
                key_id,
                tenant_id,
                role_s,
                hash_hex,
                soft_budget_usd,
                max_budget_usd,
                rpm,
                tpm,
                cache_ns,
                exp,
                revoked_i,
            ))
        });
        let mut out = Vec::new();
        if let Ok(iter) = rows {
            for item in iter.flatten() {
                if let Some(sha) = hex_decode_32(&item.3) {
                    out.push(VirtualKeyRecord {
                        key_id: item.0,
                        tenant_id: item.1,
                        role: str_to_role(&item.2),
                        key_sha256: sha,
                        allowed_tiers: None,
                        soft_budget_usd: item.4,
                        max_budget_usd: item.5,
                        rate_limit_rpm: item.6.map(|v| v.max(0) as u32),
                        rate_limit_tpm: item.7.map(|v| v.max(0) as u64),
                        cache_namespace: item.8,
                        expires_at_epoch_secs: item.9.map(|v| v.max(0) as u64),
                        revoked: item.10 != 0,
                    });
                }
            }
        }
        out
    }

    pub fn record_policy_revision(&self, version: &str, actor: &str, yaml_body: &str) {
        let Some(ref lock) = self.conn else {
            return;
        };
        if let Ok(conn) = lock.lock() {
            let _ = conn.execute(
                "INSERT INTO policy_revisions (version, actor, yaml_body, created_at_unix)
                 VALUES (?1, ?2, ?3, ?4)",
                params![version, actor, yaml_body, now_unix_secs()],
            );
        }
    }

    pub fn list_policy_revisions(&self, limit: usize) -> Vec<PolicyRevisionRecord> {
        let Some(ref lock) = self.conn else {
            return Vec::new();
        };
        let Ok(conn) = lock.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, version, actor, created_at_unix, yaml_body
             FROM policy_revisions ORDER BY id DESC LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![limit.max(1) as i64], |row| {
            let full_yaml: String = row.get(4)?;
            let preview: String = full_yaml.chars().take(160).collect();
            Ok(PolicyRevisionRecord {
                id: row.get(0)?,
                version: row.get(1)?,
                actor: row.get(2)?,
                created_at_unix: row.get(3)?,
                yaml_preview: preview,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    pub fn record_audit_event(&self, actor: &str, action: &str, target: &str, outcome: &str) {
        let Some(ref lock) = self.conn else {
            return;
        };
        if let Ok(conn) = lock.lock() {
            let _ = conn.execute(
                "INSERT INTO audit_events (timestamp_unix, actor, action, target, outcome)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![now_unix_secs(), actor, action, target, outcome],
            );
        }
    }

    pub fn list_audit_events(&self, limit: usize) -> Vec<StoredAuditRecord> {
        let Some(ref lock) = self.conn else {
            return Vec::new();
        };
        let Ok(conn) = lock.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, timestamp_unix, actor, action, target, outcome
             FROM audit_events ORDER BY id DESC LIMIT ?1",
        ) else {
            return Vec::new();
        };
        let Ok(rows) = stmt.query_map(params![limit.max(1) as i64], |row| {
            Ok(StoredAuditRecord {
                id: row.get(0)?,
                timestamp_unix: row.get(1)?,
                actor: row.get(2)?,
                action: row.get(3)?,
                target: row.get(4)?,
                outcome: row.get(5)?,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::parse_secret_or_sha256;

    #[test]
    fn test_sqlite_wal_store_persists_keys_revisions_and_audit_across_reopen() {
        let db_path =
            std::env::temp_dir().join(format!("loom_store_test_{}.sqlite", uuid::Uuid::new_v4()));
        let rec = VirtualKeyRecord {
            key_id: "k-persist-1".into(),
            tenant_id: "acme".into(),
            role: KeyRole::Inference,
            key_sha256: parse_secret_or_sha256("sk-acme-durable-secret").unwrap(),
            allowed_tiers: None,
            soft_budget_usd: Some(5.0),
            max_budget_usd: Some(25.0),
            rate_limit_rpm: Some(120),
            rate_limit_tpm: Some(50_000),
            cache_namespace: "acme".into(),
            expires_at_epoch_secs: None,
            revoked: false,
        };

        {
            let store = ControlPlaneStore::open(&db_path).unwrap();
            assert!(store.is_enabled());
            store.upsert_virtual_key(&rec).unwrap();
            store.record_policy_revision("2.1", "admin-1", "version: '2.1'\n");
            store.record_audit_event("admin-1", "rotate_key", "k-persist-1", "ok");
        }

        // Re-open fresh handle to verify WAL durability across restarts
        {
            let store = ControlPlaneStore::open(&db_path).unwrap();
            let loaded = store.load_virtual_keys();
            assert_eq!(loaded.len(), 1);
            assert_eq!(loaded[0].key_id, "k-persist-1");
            assert_eq!(loaded[0].tenant_id, "acme");
            assert!(!loaded[0].revoked);

            assert!(store.mark_key_revoked("k-persist-1").unwrap());
            let after_rev = store.load_virtual_keys();
            assert!(after_rev[0].revoked);

            let revs = store.list_policy_revisions(10);
            assert_eq!(revs.len(), 1);
            assert_eq!(revs[0].version, "2.1");

            let audits = store.list_audit_events(10);
            assert_eq!(audits.len(), 1);
            assert_eq!(audits[0].action, "rotate_key");
        }
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", db_path.display()));
    }
}
