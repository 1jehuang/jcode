/// RAII guard that marks a session as actively streaming for its lifetime.
///
/// Wraps the on-disk streaming marker from `jcode-storage` (cleared on every
/// exit path so presence UIs never show a phantom streaming session) and
/// additionally holds a macOS power assertion when sleep prevention is enabled
/// (`[power].prevent_sleep_while_streaming` and not disabled by
/// `JCODE_DISABLE_POWER_INHIBIT`) so the system does not idle-sleep in the
/// middle of a streaming model response.
pub struct StreamingGuard {
    _marker: crate::storage::StreamingGuard,
    #[allow(dead_code)]
    sleep_assertion: Option<crate::platform::PowerAssertion>,
}

impl StreamingGuard {
    pub fn new(session_id: impl Into<String>) -> Self {
        let sleep_assertion = crate::power_inhibit::is_enabled().then(|| {
            crate::platform::PowerAssertion::prevent_user_idle_system_sleep(
                "Jcode streaming model response",
            )
        });
        Self {
            _marker: crate::storage::StreamingGuard::new(session_id),
            sleep_assertion,
        }
    }
}
