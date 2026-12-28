//! Per-response counters are distinct from billing and cumulative turn usage.
use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};
use serde::{Deserialize, Deserializer, Serialize};

/// Opt into the final native inference counters for this POST or result lookup.
pub const RESPONSE_USAGE_HEADER: &str = "x-jcode-response-usage";
/// Old relays reject unknown fields on a successful GET /result receipt.
pub const SESSION_API_COST_HEADER: &str = "x-jcode-session-api-cost";

/// Measurements from the response that produced the assistant's final reply.
/// Unknown counters stay absent. A measured zero is distinct from unknown.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize)]
pub struct ResponseUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_includes_cache: Option<bool>,
}

impl ResponseUsage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.cache_read_input_tokens.is_none()
            && self.cache_creation_input_tokens.is_none()
    }
}

// Serde's derived struct visitor also accepts positional arrays. Require an
// object even when nested, then keep the normal unknown/duplicate field checks.
impl<'de> Deserialize<'de> for ResponseUsage {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = ResponseUsage;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a response usage object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<ResponseUsage, A::Error> {
                #[derive(Deserialize)]
                #[serde(remote = "ResponseUsage", deny_unknown_fields)]
                struct Counters {
                    input_tokens: Option<u64>,
                    output_tokens: Option<u64>,
                    cache_read_input_tokens: Option<u64>,
                    cache_creation_input_tokens: Option<u64>,
                    input_includes_cache: Option<bool>,
                }
                Counters::deserialize(MapAccessDeserializer::new(map))
            }
        }
        deserializer.deserialize_map(Object)
    }
}

enum ProgressRead {
    Full,
    Probe,
    After(usize, usize),
}

#[derive(Default)]
pub(super) struct ReceiptHeaders {
    progress: Option<ProgressRead>,
    pub(super) serving_model: bool,
    response_usage: Option<bool>,
    session_api_cost: Option<bool>,
    execution_environments: Option<bool>,
}

impl ReceiptHeaders {
    pub(super) fn set_progress_read(&mut self, value: &str) {
        // A duplicate or invalid header never selects a partial response.
        self.progress = Some(if self.progress.is_some() {
            ProgressRead::Full
        } else if value == "probe" {
            ProgressRead::Probe
        } else if let Some((events, text)) = value.split_once(':')
            && let (Ok(events), Ok(text)) = (events.parse(), text.parse())
            && (events, text) != (0, 0)
            && value == format!("{events}:{text}")
        {
            ProgressRead::After(events, text)
        } else {
            ProgressRead::Full
        });
    }

    #[cfg(target_os = "linux")]
    pub(super) fn forwarded(serving_model: bool, after: Option<(usize, usize)>) -> Self {
        Self {
            serving_model,
            progress: after.map(|(events, text)| ProgressRead::After(events, text)),
            ..Self::default()
        }
    }

    pub(super) fn probe(&self) -> bool {
        matches!(self.progress.as_ref(), Some(ProgressRead::Probe))
    }

    pub(super) fn after(&self) -> Option<(usize, usize)> {
        match self.progress.as_ref()? {
            ProgressRead::After(events, text) => Some((*events, *text)),
            _ => None,
        }
    }

    pub(super) fn set_session_api_cost(&mut self, value: &str) {
        self.session_api_cost = Some(self.session_api_cost.is_none() && value == "1");
    }

    pub(super) fn include_session_api_cost(&self) -> bool {
        self.session_api_cost == Some(true)
    }

    pub(super) fn set_execution_environments(&mut self, value: &str) {
        self.execution_environments = Some(self.execution_environments.is_none() && value == "1");
    }

    pub(super) fn include_environments(&self) -> bool {
        self.execution_environments == Some(true)
    }

    pub(super) fn set_response_usage(&mut self, value: &str) {
        // Ambiguous duplicate headers do not opt a legacy client into a new shape.
        self.response_usage = Some(self.response_usage.is_none() && value == "1");
    }

    pub(super) fn include_usage(&self) -> bool {
        self.response_usage == Some(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::TurnUsage;
    use serde_json::json;

    #[test]
    fn response_usage_is_an_object_of_optional_counters_not_a_turn_total() {
        let empty = ResponseUsage::default();
        assert!(empty.is_empty());
        assert_eq!(serde_json::to_value(empty).unwrap(), json!({}));
        assert!(
            ResponseUsage {
                input_includes_cache: Some(true),
                ..empty
            }
            .is_empty()
        );
        for object in [
            json!({"input_tokens": 0}),
            json!({"output_tokens": u64::MAX}),
            json!({"cache_read_input_tokens": 0, "input_includes_cache": false}),
            json!({"cache_creation_input_tokens": 8}),
        ] {
            let usage: ResponseUsage = serde_json::from_value(object.clone()).unwrap();
            assert!(!usage.is_empty());
            assert_eq!(serde_json::to_value(usage).unwrap(), object);
        }
        for invalid in [
            r#"[1,2,3,4,true]"#,
            r#"{"tokens":9}"#,
            r#"{"input_tokens":1,"api_cost_usd":0.5}"#,
            r#"{"input_tokens":1,"input_tokens":2}"#,
            r#"{"input_tokens":-1}"#,
            r#"{"output_tokens":1.5}"#,
            r#"{"cache_read_input_tokens":"6"}"#,
            r#"{"input_includes_cache":1}"#,
        ] {
            assert!(
                serde_json::from_str::<ResponseUsage>(invalid).is_err(),
                "{invalid}"
            );
            let nested = format!(r#"{{"response_usage":{invalid}}}"#);
            assert!(
                serde_json::from_str::<std::collections::BTreeMap<String, ResponseUsage>>(&nested)
                    .is_err()
            );
        }
        let mut aggregate: TurnUsage = serde_json::from_value(json!({
            "model":"native", "tokens":100, "response_usage":{"output_tokens":7}
        }))
        .unwrap();
        assert_eq!(aggregate.response_usage, None);
        aggregate.response_usage = Some(ResponseUsage {
            output_tokens: Some(7),
            ..empty
        });
        let wire = serde_json::to_value(aggregate).unwrap();
        assert!(wire.get("response_usage").is_none());
        assert_eq!(wire["tokens"], 100);
    }
}
