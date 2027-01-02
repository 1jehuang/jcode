//! Display-only hosted execution metadata. Never include attachment identifiers,
//! connection details, paths or tool content in this wire type.
use serde::{Deserialize, Deserializer, Serialize};

pub const MAX_EXECUTION_ENVIRONMENTS: usize = 32;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionEnvironment {
    pub kind: ExecutionEnvironmentKind,
    pub name: String,
    pub state: ExecutionEnvironmentState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionEnvironmentKind {
    Sandbox,
    Device,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutionEnvironmentState {
    Busy,
    Idle,
    Offline,
}

impl ExecutionEnvironmentKind {
    pub fn valid_name(self, name: &str) -> bool {
        if name.len() > 48 {
            return false;
        }
        match self {
            Self::Sandbox => name.strip_prefix("Sandbox ").is_some_and(|n| {
                !n.is_empty() && !n.starts_with('0') && n.bytes().all(|b| b.is_ascii_digit())
            }),
            Self::Device => {
                name.as_bytes()
                    .first()
                    .is_some_and(u8::is_ascii_alphanumeric)
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                    && !["sandbox", "local", "runtime", "gateway", "jcode-cloud"]
                        .iter()
                        .any(|reserved| name.eq_ignore_ascii_case(reserved))
                    && !["sk-", "jck_", "ghp_", "github_pat_"].iter().any(|prefix| {
                        name.get(..prefix.len())
                            .is_some_and(|s| s.eq_ignore_ascii_case(prefix))
                    })
            }
        }
    }
}

/// Revalidate even typed provider data before sending it to another device.
/// Retain first occurrence and order. A broken list isn't an explicit clear.
pub fn sanitize_execution_environments(
    rows: Vec<ExecutionEnvironment>,
) -> Option<Vec<ExecutionEnvironment>> {
    let empty = rows.is_empty();
    let mut clean: Vec<ExecutionEnvironment> = Vec::new();
    for row in rows.into_iter().take(MAX_EXECUTION_ENVIRONMENTS) {
        if row.kind.valid_name(&row.name)
            && !clean
                .iter()
                .any(|prior| prior.kind == row.kind && prior.name == row.name)
        {
            clean.push(row);
        }
    }
    (empty || !clean.is_empty()).then_some(clean)
}

/// A future or malformed display hint must never interrupt a turn. Consume an
/// oversized array without storing or decoding its tail as execution records.
pub fn deserialize_execution_environments<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<ExecutionEnvironment>>, D::Error> {
    use serde::de::{IgnoredAny, MapAccess, SeqAccess, Visitor};
    struct Snapshot;
    impl<'de> Visitor<'de> for Snapshot {
        type Value = Option<Vec<ExecutionEnvironment>>;

        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an optional list of execution environments")
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            for index in 0..MAX_EXECUTION_ENVIRONMENTS {
                let Some(value) = seq.next_element::<serde_json::Value>()? else {
                    if index == 0 {
                        return Ok(Some(Vec::new()));
                    }
                    break;
                };
                // Derived serde enums can also accept {"device":null}. The
                // display contract only permits literal strings in an object.
                if value["kind"].is_string()
                    && value["state"].is_string()
                    && let Ok(row) = serde_json::from_value(value)
                {
                    rows.push(row);
                }
            }
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok(if rows.is_empty() {
                None
            } else {
                sanitize_execution_environments(rows)
            })
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_str<E>(self, _: &str) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_bool<E>(self, _: bool) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_i64<E>(self, _: i64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_u64<E>(self, _: u64) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_f64<E>(self, _: f64) -> Result<Self::Value, E> {
            Ok(None)
        }
    }
    deserializer.deserialize_any(Snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[derive(Deserialize)]
    struct Frame {
        #[serde(default, deserialize_with = "deserialize_execution_environments")]
        rows: Option<Vec<ExecutionEnvironment>>,
        seq: u64,
    }

    fn decoded(input: Value) -> Value {
        let frame: Frame =
            serde_json::from_str(&json!({"rows":input,"seq":5}).to_string()).unwrap();
        assert_eq!(frame.seq, 5);
        serde_json::to_value(frame.rows).unwrap()
    }

    #[test]
    fn only_bounded_device_names_and_numbered_sandboxes_are_displayable() {
        use ExecutionEnvironmentKind::{Device, Sandbox};
        for name in ["xps14", "9", "Build.2_3-4", &"a".repeat(48)] {
            assert!(Device.valid_name(name));
            assert!(!Sandbox.valid_name(name));
        }
        for name in [
            "Sandbox 1",
            "Sandbox 123",
            &format!("Sandbox {}", "9".repeat(40)),
        ] {
            assert!(Sandbox.valid_name(name));
            assert!(!Device.valid_name(name));
        }
        for name in [
            "",
            "Sandbox",
            "Sandbox 0",
            "Sandbox 01",
            "sandbox 1",
            "Sandbox -5",
            "Sandbox 2\n",
            "Sandbox １",
            "LOCAL",
            "Runtime",
            "Gateway",
            "Jcode-Cloud",
            "ghP_test",
            "SK-test",
            "jck_fixture",
            "GitHub_PAT_fixture",
            "a@example.test",
            ".hidden",
            "_name",
            "-name",
            "a/b",
            "a:b",
            "a\\b",
            "a\0",
            "é",
            &"x".repeat(49),
            &format!("Sandbox {}", "9".repeat(41)),
        ] {
            assert!(
                !Sandbox.valid_name(name) && !Device.valid_name(name),
                "{name:?}"
            );
        }
    }

    #[test]
    fn malformed_optional_rows_do_not_break_progress_or_mean_an_explicit_clear() {
        assert!(
            serde_json::from_str::<Frame>(r#"{"seq":1}"#)
                .unwrap()
                .rows
                .is_none()
        );
        assert_eq!(decoded(json!([])), json!([]));
        for invalid in [
            json!(null),
            json!(false),
            json!("not a list"),
            json!(-2),
            json!(2),
            json!(0.5),
            json!({"key": ["private"]}),
            json!([null, [], {}, ["device", "desk", "busy"]]),
            json!([{"kind":"device","name":"/private","state":"busy"}]),
        ] {
            assert!(decoded(invalid).is_null());
        }
        let device = json!({"kind":"device","name":"xps14","state":"offline"});
        let sandbox = json!({"kind":"sandbox","name":"Sandbox 1","state":"idle"});
        let input = json!([
            {"kind":"device","name":"xps14","state":"offline","path":"/private","token":"fixture"},
            {"kind":"device","name":"xps14","state":"busy"},
            {"kind":"device","name":["desk"],"state":"busy"},
            {"kind":"unknown","name":"desk","state":"busy"},
            {"kind":{"device":null},"name":"desk","state":"busy"},
            {"kind":"device","name":"desk","state":{"idle":null}},
            {"kind":"sandbox","name":"Sandbox 4","state":"future"},
            sandbox
        ]);
        assert_eq!(decoded(input), json!([device, sandbox]));
    }

    #[test]
    fn malformed_slots_also_count_toward_the_scan_limit() {
        let mut many: Vec<_> = (1..=64)
            .map(|i| json!({"kind":"sandbox","name":format!("Sandbox {i}"),"state":"busy"}))
            .collect();
        assert_eq!(decoded(json!(many)), json!(&many[..32]));
        many[0] = Value::Null;
        assert_eq!(decoded(json!(many)), json!(&many[1..32]));
        many[..32].fill(Value::Null);
        assert!(decoded(json!(many)).is_null());
    }
}
