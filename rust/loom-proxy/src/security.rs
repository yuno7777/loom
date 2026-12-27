use dashmap::DashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Instant;

/// Validates an upstream URL against SSRF vectors (LOOM-SEC-008):
/// - Allows only `http://` and `https://` schemes.
/// - Always blocks cloud metadata endpoints (`169.254.169.254`, `169.254.0.0/16`,
///   `fe80::/10`, `fd00:ec2::254`, `metadata.google.internal`).
/// - When `allow_private_upstreams == false` (strict production), also blocks loopback
///   and RFC1918/ULA private ranges.
pub fn validate_upstream_url(raw_url: &str, allow_private_upstreams: bool) -> Result<(), String> {
    let parsed = reqwest::Url::parse(raw_url.trim())
        .map_err(|e| format!("invalid upstream URL '{raw_url}': {e}"))?;

    let scheme = parsed.scheme();
    if scheme != "http" && scheme != "https" {
        return Err(format!(
            "forbidden upstream URL scheme '{scheme}'; only http and https are allowed"
        ));
    }

    let Some(host_str) = parsed.host_str() else {
        return Err("upstream URL missing host".to_string());
    };
    let host_lower = host_str.trim_matches(['[', ']']).to_ascii_lowercase();

    // Always block cloud metadata hostnames even in dev mode!
    if matches!(
        host_lower.as_str(),
        "metadata.google.internal"
            | "metadata.goog"
            | "instance-data"
            | "169.254.169.254"
            | "fd00:ec2::254"
    ) {
        return Err(format!(
            "blocked SSRF cloud metadata endpoint: '{host_lower}'"
        ));
    }

    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        check_ip_ssrf(ip, allow_private_upstreams)?;
    } else if !allow_private_upstreams && host_lower == "localhost" {
        return Err("blocked localhost upstream in strict SSRF mode".to_string());
    }

    Ok(())
}

pub fn check_ip_ssrf(ip: IpAddr, allow_private_upstreams: bool) -> Result<(), String> {
    match ip {
        IpAddr::V4(v4) => {
            if is_always_blocked_v4(v4) {
                return Err(format!("blocked link-local/metadata IPv4 address: {v4}"));
            }
            if !allow_private_upstreams
                && (v4.is_loopback()
                    || v4.is_private()
                    || v4.is_unspecified()
                    || v4.is_broadcast()
                    || is_cgnat_v4(v4))
            {
                return Err(format!("blocked private/loopback IPv4 address: {v4}"));
            }
        }
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return check_ip_ssrf(IpAddr::V4(mapped_v4), allow_private_upstreams);
            }
            if is_always_blocked_v6(v6) {
                return Err(format!("blocked link-local/metadata IPv6 address: {v6}"));
            }
            if !allow_private_upstreams
                && (v6.is_loopback() || v6.is_unspecified() || is_ula_v6(v6))
            {
                return Err(format!("blocked private/loopback IPv6 address: {v6}"));
            }
        }
    }
    Ok(())
}

fn is_always_blocked_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    // 169.254.0.0/16 link-local & cloud IMDS (169.254.169.254)
    o[0] == 169 && o[1] == 254
}

fn is_cgnat_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (64..=127).contains(&o[1])
}

fn is_always_blocked_v6(ip: Ipv6Addr) -> bool {
    let s = ip.segments();
    // fe80::/10 link-local or AWS IMDSv2 fd00:ec2::254
    (s[0] & 0xffc0) == 0xfe80 || (s[0] == 0xfd00 && s[1] == 0x0ec2)
}

fn is_ula_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

/// Redacts API keys, bearer tokens, and common secret patterns before emitting logs (LOOM-SEC-008).
pub fn redact_secrets(input: &str) -> String {
    fn has_secret_prefix(tok: &str) -> bool {
        let stripped = tok.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | '(' | ')'));
        stripped.starts_with("sk-")
            || stripped.starts_with("AIza")
            || stripped.starts_with("gsk_")
            || stripped.starts_with("xai-")
            || stripped.starts_with("ghp_")
            || stripped.starts_with("AKIA")
    }

    let mut out = String::with_capacity(input.len());
    for word in input.split_inclusive(char::is_whitespace) {
        let trimmed = word.trim();
        let trailing_ws = word.chars().last().filter(|c| c.is_whitespace());
        if has_secret_prefix(trimmed) {
            out.push_str("[REDACTED]");
            if let Some(ws) = trailing_ws {
                out.push(ws);
            }
        } else if let Some((lhs, rhs)) = trimmed.split_once('=').or_else(|| trimmed.split_once(':'))
        {
            if has_secret_prefix(rhs) {
                let sep = if trimmed.contains('=') { '=' } else { ':' };
                out.push_str(lhs);
                out.push(sep);
                out.push_str("[REDACTED]");
                if let Some(ws) = trailing_ws {
                    out.push(ws);
                }
            } else {
                out.push_str(word);
            }
        } else {
            out.push_str(word);
        }
    }

    // Also redact "Bearer <next_token>" pairs
    let mut final_out = String::with_capacity(out.len());
    let mut prev_was_bearer = false;
    for chunk in out.split_inclusive(char::is_whitespace) {
        let trimmed = chunk.trim();
        if prev_was_bearer && !trimmed.is_empty() {
            final_out.push_str("[REDACTED]");
            if let Some(ws) = chunk.chars().last().filter(|c| c.is_whitespace()) {
                final_out.push(ws);
            }
            prev_was_bearer = false;
        } else {
            prev_was_bearer = trimmed.eq_ignore_ascii_case("bearer");
            final_out.push_str(chunk);
        }
    }
    final_out
}

#[derive(Debug, Clone)]
pub struct RateLimitDecision {
    pub allowed: bool,
    pub limit_rpm: u32,
    pub remaining_rpm: u32,
    pub retry_after_secs: u64,
}

#[derive(Debug, Clone)]
struct TenantBucket {
    rpm_tokens: f64,
    tpm_tokens: f64,
    last_refill: Instant,
}

/// Per-tenant RPM + TPM token-bucket rate limiter (LOOM-SEC-008).
#[derive(Default)]
pub struct TenantRateLimiter {
    buckets: DashMap<String, TenantBucket>,
}

impl TenantRateLimiter {
    pub fn new() -> Self {
        Self {
            buckets: DashMap::new(),
        }
    }

    pub fn check_and_consume(
        &self,
        tenant_id: &str,
        rpm_limit: Option<u32>,
        tpm_limit: Option<u64>,
        estimated_tokens: u64,
    ) -> RateLimitDecision {
        let Some(rpm) = rpm_limit.filter(|&r| r > 0) else {
            return RateLimitDecision {
                allowed: true,
                limit_rpm: 0,
                remaining_rpm: 0,
                retry_after_secs: 0,
            };
        };

        let rpm_cap = rpm as f64;
        let tpm_cap = tpm_limit.unwrap_or(u64::MAX / 2) as f64;
        let now = Instant::now();

        let mut entry = self
            .buckets
            .entry(tenant_id.to_string())
            .or_insert_with(|| TenantBucket {
                rpm_tokens: rpm_cap,
                tpm_tokens: tpm_cap,
                last_refill: now,
            });

        let elapsed_secs = now.duration_since(entry.last_refill).as_secs_f64();
        entry.last_refill = now;
        entry.rpm_tokens = (entry.rpm_tokens + elapsed_secs * (rpm_cap / 60.0)).min(rpm_cap);
        if tpm_limit.is_some() {
            entry.tpm_tokens = (entry.tpm_tokens + elapsed_secs * (tpm_cap / 60.0)).min(tpm_cap);
        }

        let need_tokens = estimated_tokens.max(1) as f64;
        let rpm_ok = entry.rpm_tokens >= 1.0;
        let tpm_ok = tpm_limit.is_none() || entry.tpm_tokens >= need_tokens;

        if rpm_ok && tpm_ok {
            entry.rpm_tokens -= 1.0;
            if tpm_limit.is_some() {
                entry.tpm_tokens -= need_tokens;
            }
            RateLimitDecision {
                allowed: true,
                limit_rpm: rpm,
                remaining_rpm: entry.rpm_tokens.floor().max(0.0) as u32,
                retry_after_secs: 0,
            }
        } else {
            let wait_rpm = if !rpm_ok {
                ((1.0 - entry.rpm_tokens) / (rpm_cap / 60.0)).ceil() as u64
            } else {
                0
            };
            let wait_tpm = if !tpm_ok && tpm_limit.is_some() {
                ((need_tokens - entry.tpm_tokens) / (tpm_cap / 60.0)).ceil() as u64
            } else {
                0
            };
            RateLimitDecision {
                allowed: false,
                limit_rpm: rpm,
                remaining_rpm: 0,
                retry_after_secs: wait_rpm.max(wait_tpm).max(1),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ssrf_blocks_metadata_and_file_scheme() {
        assert!(validate_upstream_url("http://169.254.169.254/latest/meta-data", true).is_err());
        assert!(
            validate_upstream_url("http://metadata.google.internal/computeMetadata", true).is_err()
        );
        assert!(validate_upstream_url("file:///etc/passwd", true).is_err());
        assert!(validate_upstream_url("http://127.0.0.1:8081/v1", true).is_ok());
        assert!(validate_upstream_url("http://127.0.0.1:8081/v1", false).is_err());
        assert!(validate_upstream_url("https://api.openai.com/v1/chat/completions", false).is_ok());
    }

    #[test]
    fn test_secret_redaction() {
        let msg = "Auth failed: Authorization: Bearer eyJhbGciOi.secret123 key=sk-proj-abc12345 AIzaSyD123456";
        let clean = redact_secrets(msg);
        assert!(!clean.contains("eyJhbGciOi"));
        assert!(!clean.contains("sk-proj-abc12345"));
        assert!(!clean.contains("AIzaSyD123456"));
        assert!(clean.contains("[REDACTED]"));
    }

    #[test]
    fn test_tenant_rate_limiter_enforces_rpm_and_tpm() {
        let rl = TenantRateLimiter::new();
        assert!(rl.check_and_consume("t1", Some(2), Some(100), 40).allowed);
        assert!(rl.check_and_consume("t1", Some(2), Some(100), 40).allowed);
        // 3rd request exceeds RPM=2
        let d3 = rl.check_and_consume("t1", Some(2), Some(100), 10);
        assert!(!d3.allowed);
        assert!(d3.retry_after_secs >= 1);
    }
}
