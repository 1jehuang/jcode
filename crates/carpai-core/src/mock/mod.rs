//! # Mock Implementations
//!
//! Mock implementations of all core traits for testing and development.
//! Activated via the `mock` feature gate.
//!
//! ## Usage by Other Teams
//!
//! - **ma-guoyang**: Use `MockInferenceBackend` to test gRPC handlers without a real LLM
//! - **Paw-brave**: Use `MockSessionStore` to test TUI rendering without real session persistence

pub mod event_bus;
pub mod filesystem;
pub mod inference;
pub mod memory;
pub mod session_store;
pub mod tool_executor;

use carpai_internal::*;
use std::sync::Arc;

/// Build a complete mock AgentContext for testing
pub fn build_mock_agent_context() -> AgentContext {
    // Minimal AllowAllAuth provider
    use crate::{AuthError, AuthToken, Permission, UserInfo, UserTier};
    use carpai_internal::AuthProvider;
    struct AllowAllAuth;
    #[async_trait::async_trait]
    impl AuthProvider for AllowAllAuth {
        async fn verify_token(&self, _: &str) -> Result<UserInfo, AuthError> {
            Ok(UserInfo { user_id: "mock".into(), username: "mock".into(), display_name: None, roles: vec![], tier: UserTier::Free, expires_at: u64::MAX, metadata: Default::default() })
        }
        async fn authenticate(&self, _: &str, _: &str) -> Result<AuthToken, AuthError> {
            Ok(AuthToken { access_token: "mock".into(), refresh_token: "mock".into(), token_type: "Bearer".into(), expires_in: 3600 })
        }
        async fn check_permission(&self, _: &str, _: &Permission) -> Result<bool, AuthError> { Ok(true) }
        async fn refresh_token(&self, _: &str) -> Result<AuthToken, AuthError> {
            Ok(AuthToken { access_token: "mock".into(), refresh_token: "mock".into(), token_type: "Bearer".into(), expires_in: 3600 })
        }
        async fn revoke_token(&self, _: &str) -> Result<(), AuthError> { Ok(()) }
        fn validate_api_key_format(&self, _: &str) -> bool { true }
    }
    AgentContextBuilder::new(AppConfig::default())
        .with_sessions(Arc::new(session_store::MockSessionStore::default()))
        .with_tools(Arc::new(tool_executor::MockToolExecutor::default()))
        .with_inference(Arc::new(inference::MockInferenceBackend))
        .with_fs(Arc::new(filesystem::MockFileSystem::new()))
        .with_events(Arc::new(event_bus::MockEventBus::default()))
        .with_memory(Arc::new(memory::MockMemoryBackend::default()))
        .with_auth(Arc::new(AllowAllAuth))
        .build()
        .expect("Mock AgentContext assembly")
}
