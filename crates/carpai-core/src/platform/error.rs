use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq)]
pub enum AuthFailureReason {
    InvalidToken,
    TokenExpired,
    InsufficientPermissions,
    TenantMismatch,
}

impl std::fmt::Display for AuthFailureReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidToken => write!(f, "invalid token"),
            Self::TokenExpired => write!(f, "token expired"),
            Self::InsufficientPermissions => write!(f, "insufficient permissions"),
            Self::TenantMismatch => write!(f, "tenant mismatch"),
        }
    }
}

#[derive(Debug, Error)]
pub enum CarpAiError {
    #[error("Validation error: {message}")]
    ValidationError { message: String, field: String },
    #[error("Auth failed: {reason:?}")]
    AuthError { reason: AuthFailureReason },
    #[error("Not found: {resource_type}/{id}")]
    NotFound { resource_type: String, id: String },
    #[error("Rate limited")]
    RateLimited { retry_after: Duration },
    #[error("Tenant access denied: {requested_tenant}")]
    TenantAccessDenied { requested_tenant: String },
    #[error("Quota exceeded: {quota_type}")]
    QuotaExceeded {
        quota_type: String,
        limit: u64,
        current: u64,
    },
    #[error("Tool failed: {tool_name}")]
    ToolExecutionFailed { tool_name: String, error: String },
    #[error("Inference failed: {provider}")]
    InferenceFailed { provider: String, error: String },
    #[error("Internal error: {trace_id}")]
    Internal {
        source: anyhow::Error,
        trace_id: String,
    },
}

impl From<anyhow::Error> for CarpAiError {
    fn from(err: anyhow::Error) -> Self {
        Self::Internal {
            source: err,
            trace_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl CarpAiError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ValidationError { .. } => "VALIDATION_ERROR",
            Self::AuthError { .. } => "AUTH_FAILED",
            Self::NotFound { .. } => "NOT_FOUND",
            Self::RateLimited { .. } => "RATE_LIMITED",
            Self::TenantAccessDenied { .. } => "TENANT_ACCESS_DENIED",
            Self::QuotaExceeded { .. } => "QUOTA_EXCEEDED",
            Self::ToolExecutionFailed { .. } => "TOOL_EXECUTION_FAILED",
            Self::InferenceFailed { .. } => "INFERENCE_FAILED",
            Self::Internal { .. } => "INTERNAL_ERROR",
        }
    }
    pub fn http_status(&self) -> u16 {
        match self {
            Self::ValidationError { .. } => 400,
            Self::AuthError { .. } => 401,
            Self::NotFound { .. } => 404,
            Self::RateLimited { .. } => 429,
            Self::TenantAccessDenied { .. } => 403,
            Self::QuotaExceeded { .. } => 429,
            Self::ToolExecutionFailed { .. } => 500,
            Self::InferenceFailed { .. } => 502,
            Self::Internal { .. } => 500,
        }
    }
}

pub type Result<T> = std::result::Result<T, CarpAiError>;
