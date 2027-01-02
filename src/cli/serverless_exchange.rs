/// Transport-level failure (timeout, DNS, connect, reset), not a gateway answer.
pub(super) fn serverless_exchange_network_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.to_string().starts_with("timed out reaching ")
            || cause
                .downcast_ref::<reqwest::Error>()
                .is_some_and(|e| e.status().is_none() && !e.is_builder())
            || crate::network_retry::classify_network_interruption(cause).is_some()
    })
}

#[cfg(test)]
#[path = "serverless_exchange_network_tests.rs"]
mod serverless_exchange_network_tests;
