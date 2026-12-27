//! Optional custom Root CA and mutual TLS (mTLS) client configuration for upstream
//! providers and `loom_brain` connections (`LOOM-SEC-012`).

use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct TlsClientConfig {
    pub ca_cert_path: Option<String>,
    pub client_cert_path: Option<String>,
    pub client_key_path: Option<String>,
}

impl TlsClientConfig {
    pub fn from_env() -> Self {
        Self {
            ca_cert_path: std::env::var("LOOM_UPSTREAM_CA_CERT")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            client_cert_path: std::env::var("LOOM_CLIENT_CERT")
                .ok()
                .filter(|s| !s.trim().is_empty()),
            client_key_path: std::env::var("LOOM_CLIENT_KEY")
                .ok()
                .filter(|s| !s.trim().is_empty()),
        }
    }

    /// Applies optional custom CA certificate and mTLS client identity PEMs to a `reqwest::ClientBuilder`.
    pub fn apply_to_builder(
        &self,
        mut builder: reqwest::ClientBuilder,
    ) -> Result<reqwest::ClientBuilder, String> {
        if let Some(ref ca_path) = self.ca_cert_path {
            let pem = read_pem_file(ca_path)?;
            let cert = reqwest::Certificate::from_pem(&pem)
                .map_err(|e| format!("invalid CA PEM at {ca_path}: {e}"))?;
            builder = builder.add_root_certificate(cert);
        }
        if let (Some(ref cert_path), Some(ref key_path)) =
            (&self.client_cert_path, &self.client_key_path)
        {
            let mut combined = read_pem_file(cert_path)?;
            combined.push(b'\n');
            combined.extend_from_slice(&read_pem_file(key_path)?);
            let identity = reqwest::Identity::from_pem(&combined).map_err(|e| {
                format!("invalid mTLS client cert/key ({cert_path}, {key_path}): {e}")
            })?;
            builder = builder.identity(identity);
        }
        Ok(builder)
    }
}

fn read_pem_file(path: impl AsRef<Path>) -> Result<Vec<u8>, String> {
    let p = path.as_ref();
    std::fs::read(p).map_err(|e| format!("failed reading PEM file {}: {e}", p.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_tls_config_builds_cleanly() {
        let cfg = TlsClientConfig::default();
        let builder = cfg
            .apply_to_builder(reqwest::Client::builder())
            .expect("empty TLS config should pass");
        assert!(builder.build().is_ok());
    }

    #[test]
    fn test_missing_ca_file_returns_clear_error() {
        let cfg = TlsClientConfig {
            ca_cert_path: Some("/nonexistent/ca.pem".to_string()),
            ..Default::default()
        };
        let err = cfg
            .apply_to_builder(reqwest::Client::builder())
            .unwrap_err();
        assert!(err.contains("failed reading PEM file"));
    }
}
