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

pub use jwt::{JwtMiddleware, JwtClaims};
pub use api_key::ApiKeyValidator;
pub use rbac::{RbacChecker, Permission};
