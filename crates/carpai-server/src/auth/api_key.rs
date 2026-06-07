//! API-Key validation — validates against config/database keys

use axum::{
    extract::{Extension, Request},
    http::StatusCode,
    middleware::Next,
    response::Response,
};
use std::sync::Arc;
use tracing::warn;

const API_KEY_HEADER: &str = "X-API-Key";

/// Thread-safe API key validator loaded from config or database
#[derive(Clone)]
pub struct ApiKeyValidator {
    valid_keys: Arc<Vec<String>>,
}

impl ApiKeyValidator {
    pub fn new(valid_keys: Vec<String>) -> Self {
        Self { valid_keys: Arc::new(valid_keys) }
    }

    pub fn validate(&self, api_key: &str) -> bool {
        if self.valid_keys.is_empty() {
            // No keys configured → accept any key (dev mode)
            return !api_key.is_empty();
        }
        self.valid_keys.iter().any(|k| k == api_key)
    }

    pub fn is_configured(&self) -> bool {
        !self.valid_keys.is_empty()
    }
}

/// Axum middleware that validates API-Key header against registered keys.
///
/// Usage in router setup:
/// ```ignore
/// let validator = ApiKeyValidator::new(config.api_keys.clone());
/// app.layer(from_fn_with_state(validator, api_key_middleware));
/// ```
pub async fn api_key_middleware(
    Extension(validator): Extension<ApiKeyValidator>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let api_key = req.headers()
        .get(API_KEY_HEADER)
        .and_then(|h| h.to_str().ok())
        .ok_or_else(|| {
            warn!("Missing X-API-Key header");
            StatusCode::UNAUTHORIZED
        })?;

    if !validator.validate(api_key) {
        warn!("Invalid API key");
        return Err(StatusCode::FORBIDDEN);
    }

    Ok(next.run(req).await)
}
