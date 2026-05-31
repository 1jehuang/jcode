//! Configuration validation — P0: Production blocker
//!
//! Validates ServerConfig on startup to prevent misconfiguration.
//! Returns a list of warnings and errors. Errors block startup.

use crate::config::ServerConfig;

/// Result of config validation
#[derive(Debug)]
pub struct ConfigValidation {
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl ConfigValidation {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Validate server configuration — called on startup before binding ports
pub fn validate_config(config: &ServerConfig) -> ConfigValidation {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    // === P0: Critical checks ===

    // JWT secret must be set and strong
    if config.jwt_secret.is_empty() || config.jwt_secret == "changeme" {
        errors.push(
            "jwt_secret is empty or default 'changeme'. \
             Set CARPAI_SERVER__JWT_SECRET to a strong random string (min 32 chars).".into()
        );
    } else if config.jwt_secret.len() < 32 {
        warnings.push(format!(
            "jwt_secret is only {} chars — recommended min 32 chars for HS256.",
            config.jwt_secret.len()
        ));
    }

    // Database URL must be set
    if config.database.url.is_empty() {
        errors.push(
            "database.url is empty. Set CARPAI_SERVER__DATABASE_URL \
             (e.g. postgres://user:pass@localhost/carpai or sqlite:carpai.db).".into()
        );
    }

    // Database URL format check
    if !config.database.url.is_empty()
        && !config.database.url.starts_with("postgres")
        && !config.database.url.starts_with("sqlite")
    {
        warnings.push(format!(
            "database.url '{}' doesn't start with postgres:// or sqlite: — \
             ensure the URL is correct.",
            &config.database.url[..config.database.url.len().min(50)]
        ));
    }

    // Port must be in valid range
    if config.port == 0 {
        errors.push("port is 0 — must be a valid port number (1-65535).".into());
    }

    // TLS config consistency
    if let Some(ref tls) = config.tls {
        if !tls.cert_path.exists() {
            errors.push(format!(
                "TLS cert_path '{}' does not exist.",
                tls.cert_path.display()
            ));
        }
        if !tls.key_path.exists() {
            errors.push(format!(
                "TLS key_path '{}' does not exist.",
                tls.key_path.display()
            ));
        }
    } else {
        warnings.push(
            "TLS is not configured — server will run in plain HTTP. \
             Set tls.cert_path and tls.key_path in config or use a reverse proxy.".into()
        );
    }

    // === P1: Recommendations ===

    // Rate limiting
    if !config.rate_limit_enabled {
        warnings.push(
            "Rate limiting is disabled. Enable with rate_limit_enabled = true in production.".into()
        );
    }

    // Multi-tenant isolation
    if config.multi_tenant && config.default_tenant_id == "org-default" {
        warnings.push(
            "Multi-tenant mode enabled but using default tenant ID 'org-default'. \
             Set a unique default_tenant_id.".into()
        );
    }

    // Database connections
    if config.database.max_connections < 5 {
        warnings.push(format!(
            "database.max_connections = {} is low — consider at least 10 for production.",
            config.database.max_connections
        ));
    }

    // Redis (optional but recommended)
    if config.redis.is_none() {
        warnings.push(
            "Redis is not configured — session/memory cache will use in-memory storage. \
             Recommended to set redis.url for production.".into()
        );
    }

    ConfigValidation { errors, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DatabaseConfig, ServerConfig, TlsConfig};
    use carpai_core::CoreConfig;
    use std::path::PathBuf;

    fn base_config() -> ServerConfig {
        ServerConfig {
            core: CoreConfig::new(),
            listen_addr: "0.0.0.0".into(),
            port: 8080,
            tls: None,
            database: DatabaseConfig {
                url: "sqlite:carpai.db".into(),
                max_connections: 10,
            },
            redis: None,
            jwt_secret: "super-secret-key-at-least-32-chars!!".into(),
            jwt_expiry_hours: 24,
            multi_tenant: false,
            default_tenant_id: "org-default".into(),
            audit_log_enabled: false,
            rate_limit_enabled: false,
            rate_limit_rpm: 60,
        }
    }

    #[test]
    fn test_valid_config() {
        let config = base_config();
        let validation = validate_config(&config);
        assert!(validation.is_valid());
    }

    #[test]
    fn test_empty_jwt_secret_rejected() {
        let mut config = base_config();
        config.jwt_secret = "".into();
        let validation = validate_config(&config);
        assert!(!validation.is_valid());
    }

    #[test]
    fn test_default_jwt_secret_rejected() {
        let mut config = base_config();
        config.jwt_secret = "changeme".into();
        let validation = validate_config(&config);
        assert!(!validation.is_valid());
    }

    #[test]
    fn test_empty_database_url_rejected() {
        let mut config = base_config();
        config.database.url = "".into();
        let validation = validate_config(&config);
        assert!(!validation.is_valid());
    }

    #[test]
    fn test_missing_tls_warns() {
        let config = base_config();
        let validation = validate_config(&config);
        assert!(validation.warnings.iter().any(|w| w.contains("TLS")));
    }

    #[test]
    fn test_tls_cert_not_found_errors() {
        let mut config = base_config();
        config.tls = Some(TlsConfig {
            cert_path: PathBuf::from("/nonexistent/cert.pem"),
            key_path: PathBuf::from("/nonexistent/key.pem"),
        });
        let validation = validate_config(&config);
        assert!(!validation.is_valid());
    }
}
