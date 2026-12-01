//! Purpose: Carry one provider's immutable Responses endpoint through asynchronous transport retries.
//! Invariants: Task-local scope wraps future polling and separately spawned prewarm tasks receive an explicit endpoint.
//! Outbound module/file tree:
//! crates/jcode-provider-openai-runtime/src/transport_scope.rs
//! ├── crates/jcode-provider-openai-runtime/src/lib.rs
//! ├── external: std [runtime]
//! └── external: tokio [runtime]
//! Inbound consuming file tree:
//! crates/jcode-provider-openai-runtime/src/transport_scope.rs
//! └── crates/jcode-provider-openai-runtime/src/transport_scope_tests.rs

use super::*;

tokio::task_local! {
    static API_BASE: String;
}

pub(super) async fn with_api_base<T>(
    base: String,
    operation: impl std::future::Future<Output = T>,
) -> T {
    API_BASE.scope(base, operation).await
}

pub(super) fn api_base() -> String {
    API_BASE
        .try_with(Clone::clone)
        .unwrap_or_else(|_| OpenAIProvider::resolve_api_base())
}
