use super::*;

#[test]
fn exhaustion_immediate_defaults_on_and_is_independent_of_manual_mode() {
    let defaults: ProviderConfig = serde_json::from_str("{}").unwrap();
    assert!(defaults.exhausted_usage_immediate_failover);
    assert!(defaults.anthropic_retry_recoverable_rate_limits);
    let rotate: ProviderConfig =
        serde_json::from_str(r#"{"anthropic_retry_recoverable_rate_limits":false}"#).unwrap();
    assert!(!rotate.anthropic_retry_recoverable_rate_limits);
    let countdown: ProviderConfig =
        serde_json::from_str(r#"{"exhausted_usage_immediate_failover":false}"#).unwrap();
    assert!(!countdown.exhausted_usage_immediate_failover);
    assert_eq!(
        countdown.cross_provider_failover,
        CrossProviderFailoverMode::Countdown
    );
    let manual: ProviderConfig =
        serde_json::from_str(r#"{"cross_provider_failover":"manual"}"#).unwrap();
    assert!(manual.exhausted_usage_immediate_failover);
    assert_eq!(
        manual.cross_provider_failover,
        CrossProviderFailoverMode::Manual
    );
}
