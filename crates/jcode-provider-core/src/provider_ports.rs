//! Provider-facing ports shared by adapters and presentation layers.
//!
//! These are pure contracts. They intentionally carry no credentials, perform
//! no I/O, and do not register providers from user settings.

use serde::{Deserialize, Serialize};

/// User-selected provider preferences for one window or session.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPreference {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
}

/// Presentation-only identity for a provider selection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderPresentation {
    pub provider: String,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub available: bool,
}

/// Account routing boundary. The label is an opaque local reference and never
/// contains a token or provider response payload.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderAccountBinding {
    pub provider: String,
    pub account_label: String,
    #[serde(default)]
    pub session_scoped: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preference_fixture_round_trips_without_credentials() {
        let fixture = r#"{"provider":"openai","model":"future-model","account_label":"work"}"#;
        let preference: ProviderPreference = serde_json::from_str(fixture).unwrap();
        assert_eq!(preference.provider.as_deref(), Some("openai"));
        assert_eq!(preference.model.as_deref(), Some("future-model"));
        assert_eq!(preference.account_label.as_deref(), Some("work"));
        assert!(
            !serde_json::to_string(&preference)
                .unwrap()
                .contains("token")
        );
    }

    #[test]
    fn presentation_fixture_preserves_unknown_future_model() {
        let fixture =
            r#"{"provider":"fixture","label":"Fixture","model":"model-2099","available":true}"#;
        let presentation: ProviderPresentation = serde_json::from_str(fixture).unwrap();
        assert_eq!(presentation.model.as_deref(), Some("model-2099"));
        assert!(presentation.available);
    }

    #[test]
    fn account_binding_is_explicitly_session_scoped() {
        let binding = ProviderAccountBinding {
            provider: "claude".into(),
            account_label: "personal".into(),
            session_scoped: true,
        };
        let encoded = serde_json::to_value(&binding).unwrap();
        assert_eq!(encoded["session_scoped"], true);
        assert!(encoded.get("access_token").is_none());
    }
}
