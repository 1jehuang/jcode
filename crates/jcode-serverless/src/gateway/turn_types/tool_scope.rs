//! A client may subtract from the gateway's tools, never supply definitions.
use serde::{Deserialize, Serialize, de};
use std::collections::HashSet;

const MAX_NAMES: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolScope {
    Only(#[serde(deserialize_with = "bounded_names")] Vec<String>),
    Except(#[serde(deserialize_with = "bounded_names")] Vec<String>),
}

impl ToolScope {
    /// Names have already been resolved by the client's local tool policy.
    pub fn from_selection(
        allowed: Option<HashSet<String>>,
        disabled: HashSet<String>,
    ) -> anyhow::Result<Option<Self>> {
        let mut scope = match allowed {
            Some(names) => Self::Only(names.difference(&disabled).cloned().collect()),
            None if disabled.is_empty() => return Ok(None),
            None => Self::Except(disabled.into_iter().collect()),
        };
        let (Self::Only(names) | Self::Except(names)) = &mut scope;
        anyhow::ensure!(
            names.len() <= MAX_NAMES,
            "Too many serverless tool names (maximum {MAX_NAMES})"
        );
        anyhow::ensure!(
            names.iter().all(|n| valid_name(n)),
            "Invalid serverless tool name"
        );
        names.sort_unstable();
        Ok(Some(scope))
    }

    pub fn permits(&self, canonical: &str) -> bool {
        match self {
            Self::Only(names) => names.iter().any(|n| n == canonical),
            Self::Except(names) => !names.iter().any(|n| n == canonical),
        }
    }
}

fn valid_name(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        && jcode_tool_types::resolve_tool_name(name) == name
}

// Turn bodies may also contain large attachments. Don't allocate a vector of
// untrusted length only to reject it after reading the entire list.
fn bounded_names<'de, D: de::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    struct Names;
    impl<'de> de::Visitor<'de> for Names {
        type Value = Vec<String>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded list of canonical tool names")
        }
        fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut names = Vec::new();
            while let Some(name) = seq.next_element::<String>()? {
                if names.len() >= MAX_NAMES || !valid_name(&name) {
                    return Err(de::Error::custom("invalid tool scope"));
                }
                names.push(name);
            }
            Ok(names)
        }
    }
    d.deserialize_seq(Names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gateway::{CAP_TOOL_SCOPE_V1, SERVER_SUPPORTED_CAPABILITIES, TurnContext};
    use serde_json::json;

    #[test]
    fn omitted_and_empty_have_distinct_stable_wire_forms() {
        assert!(SERVER_SUPPORTED_CAPABILITIES.contains(&CAP_TOOL_SCOPE_V1));
        let mut context: TurnContext = serde_json::from_str("{}").unwrap();
        assert!(context.tool_scope.is_none());
        assert!(
            serde_json::to_value(&context)
                .unwrap()
                .get("tool_scope")
                .is_none()
        );
        assert_eq!(
            ToolScope::from_selection(None, HashSet::new()).unwrap(),
            None
        );
        for (allowed, disabled, expected) in [
            (Some(vec![]), vec![], json!({"only":[]})),
            (
                Some(vec!["write", "read", "bash"]),
                vec!["write"],
                json!({"only":["bash", "read"]}),
            ),
            (
                None,
                vec!["write", "edit"],
                json!({"except":["edit", "write"]}),
            ),
        ] {
            let names = |v: Vec<&str>| v.into_iter().map(str::to_owned).collect();
            context.tool_scope =
                ToolScope::from_selection(allowed.map(names), names(disabled)).unwrap();
            let wire = serde_json::to_value(&context).unwrap();
            assert_eq!(wire["tool_scope"], expected);
            assert_eq!(
                serde_json::from_value::<TurnContext>(wire).unwrap(),
                context
            );
        }
    }

    #[test]
    fn reject_invalid_names_unknown_shapes_and_excessive_lists() {
        for invalid in [
            json!({"profile":"full"}),
            json!({"only":[], "except":["read"]}),
            json!({"only":[{"name":"read", "schema":{}}]}),
            json!({"only":["*"]}),
            json!({"except":["shell_exec"]}),
            json!({"except":["functions.bash"]}),
            json!({"only":[""]}),
            json!({"only":["x".repeat(65)]}),
            json!({"except":vec!["read"; MAX_NAMES + 1]}),
        ] {
            assert!(
                serde_json::from_value::<TurnContext>(json!({"tool_scope":invalid})).is_err(),
                "{invalid}"
            );
        }
        let many = (0..=MAX_NAMES).map(|n| format!("tool{n}")).collect();
        assert!(ToolScope::from_selection(None, many).is_err());
    }
}
