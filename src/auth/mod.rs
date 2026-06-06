//! Authentication middleware (JWT + RBAC + API-Key)

pub mod jwt;
pub mod api_key;
pub mod rbac;
pub mod google;
pub mod azure;
pub mod oauth;
pub mod antigravity;
pub mod claude;
pub mod copilot;
pub mod cursor;
pub mod gemini;
pub mod codex;
pub mod external;
pub mod commands;
pub mod refresh_state;
pub mod status_types;
pub mod validation;
pub mod login_flows;
pub mod login_diagnostics;
pub mod account_store;

pub use jwt::{JwtMiddleware, JwtClaims};
pub use api_key::ApiKeyValidator;
pub use rbac::{RbacChecker, Permission};

#[derive(Debug, Clone)]
pub struct AuthState;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthStatus { Authenticated, Unauthenticated, Pending, Expired, Error(String) }
impl AuthState { pub fn new() -> Self { Self } }
pub type AuthStatusType = AuthStatus;
pub type ProviderAuthAssessment = ();
pub fn browser_suppressed() -> bool { false }
pub fn command_exists(_cmd: &str) -> bool { false }
