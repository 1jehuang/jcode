//! Persisted orchestration policy and the shared `/work-mode` command grammar.

use serde::{Deserialize, Serialize};
use std::{fmt, str::FromStr};

macro_rules! policy_enum {
    ($name:ident { $default:ident => $default_label:literal $(, $variant:ident => $label:literal)* $(,)? }) => {
        #[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "kebab-case")]
        pub enum $name { #[default] $default, $($variant),* }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(match self { Self::$default => $default_label, $(Self::$variant => $label),* })
            }
        }

        impl FromStr for $name {
            type Err = String;
            fn from_str(value: &str) -> Result<Self, Self::Err> {
                match value {
                    $default_label => Ok(Self::$default),
                    $($label => Ok(Self::$variant),)*
                    _ => Err(concat!("Expected ", $default_label $(, ", ", $label)*).into()),
                }
            }
        }
    };
}

policy_enum!(WorkMode { Auto => "auto", Single => "single", Multi => "multi", Team => "team" });
policy_enum!(WorkProfile { Balanced => "balanced", Economy => "economy", Quality => "quality" });
policy_enum!(WorkRouting { Automatic => "automatic", Manual => "manual" });
policy_enum!(WorkDirect { Adaptive => "adaptive", LeadOnly => "lead-only" });
policy_enum!(WorkBilling { Authorized => "authorized", SubscriptionOnly => "subscription-only", FreeOnly => "free-only" });

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkModeConfig {
    pub mode: WorkMode,
    pub profile: WorkProfile,
    /// None uses the current session route.
    pub lead: Option<String>,
    pub worker_pool: Vec<String>,
    /// Exact source and replacement selectors approved as equivalent or better.
    pub worker_substitutes: Vec<(String, String)>,
    pub routing: WorkRouting,
    pub max_workers: usize,
    pub direct: WorkDirect,
    #[serde(default = "default_true")]
    pub dynamic_switching: bool,
    pub retries: usize,
    pub max_handoffs: usize,
    pub max_worker_turns: usize,
    pub max_worker_tokens: Option<u64>,
    pub billing: WorkBilling,
    pub fallback_leads: Vec<String>,
    pub allow_escalation: bool,
}

impl Default for WorkModeConfig {
    fn default() -> Self {
        Self {
            mode: WorkMode::default(),
            profile: WorkProfile::default(),
            lead: None,
            worker_pool: Vec::new(),
            worker_substitutes: Vec::new(),
            routing: WorkRouting::default(),
            max_workers: 3,
            direct: WorkDirect::default(),
            dynamic_switching: true,
            retries: 1,
            max_handoffs: 4,
            max_worker_turns: 8,
            max_worker_tokens: None,
            billing: WorkBilling::default(),
            fallback_leads: Vec::new(),
            allow_escalation: false,
        }
    }
}

pub const WORK_MODE_HELP: &str = "\
/work-mode  (or /mode)  Open interactive work-mode picker\n\
/work-mode <auto|single|multi|team>  Switch mode right away\n\
  auto   : Intelligent Auto Mode (selects Single/Multi/Team dynamically)\n\
  single : Solo agent (one session, no background workers)\n\
  multi  : Adaptive Multi-Agent (Lead + scoped Workers + auto failover)\n\
  team   : Legacy swarm team (swarm + todo lanes)\n\
/work-mode status  Show settings, active/last routes, and quality gates\n\
/work-mode routes [filter]  List exact model routes (filter by provider/model)\n\
/work-mode new confirm  Archive the previous Multi-Agent plan without marking it verified\n\
/work-mode set <key> <value>\n\
  profile: economy | balanced | quality\n\
  lead: current | <route>\n\
  worker-pool, fallback-leads: clear | <route> [<route> …]\n\
  worker-substitutes: clear | <source-route> <replacement-route> … | <source-route> clear\n\
  routing: automatic | manual\n\
  direct: adaptive | lead-only\n\
  dynamic-switching: true | false\n\
  billing: authorized | subscription-only | free-only\n\
  max-workers, max-worker-turns: positive integer\n\
  retries, max-handoffs: nonnegative integer\n\
  max-worker-tokens: none | positive integer\n\
  allow-escalation: true | false\n\
Quote selectors containing spaces. Settings persist for this host.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkModeCommandResult {
    ReadOnly(String),
    Changed(String),
}

impl WorkModeConfig {
    pub fn status(&self) -> String {
        fn list(items: &[String]) -> String {
            if items.is_empty() {
                "(none)".into()
            } else {
                items.join(", ")
            }
        }
        format!(
            "Work mode: {} · profile: {} · routing: {} · direct: {} · dynamic switching: {}\n\
             Configured lead: {} · fallback leads: {}\n\
             Configured worker pool: {}\n\
             Approved Worker substitutes: {}\n\
             Limits: {} concurrent Workers, {} retries/task, {} max handoffs\n\
             Worker budget per Lead turn: {} total requests, {} total tokens\n\
             Billing: {} · escalation: {}",
            self.mode,
            self.profile,
            self.routing,
            self.direct,
            if self.dynamic_switching { "on" } else { "off" },
            self.lead.as_deref().unwrap_or("current session model"),
            list(&self.fallback_leads),
            if self.worker_pool.is_empty() { "eligible catalog routes (automatic routing)".into() } else { list(&self.worker_pool) },
            list(&self.worker_substitutes.iter().map(|(source, replacement)| {
                format!("{source} → {replacement}")
            }).collect::<Vec<_>>()),
            self.max_workers,
            self.retries,
            self.max_handoffs,
            self.max_worker_turns,
            self.max_worker_tokens
                .map_or_else(|| "unlimited".into(), |value| value.to_string()),
            self.billing,
            if self.allow_escalation { "on" } else { "off" },
        )
    }

    /// Apply a command without I/O. A rejected command never changes the config.
    /// The caller supplies exact route specs from the session host's model catalog.
    pub fn command(
        &mut self,
        args: &[&str],
        selectors: &[String],
    ) -> Result<WorkModeCommandResult, String> {
        use WorkModeCommandResult::{Changed, ReadOnly};
        let (key, values) = match args {
            [] | ["status"] | ["show"] => return Ok(ReadOnly(self.status())),
            ["help"] | ["--help"] => return Ok(ReadOnly(WORK_MODE_HELP.into())),
            ["new"] => return Ok(ReadOnly("Use /work-mode new confirm to archive the previous plan before starting unrelated work. This does not verify or delete the previous result.".into())),
            ["new", "confirm"] => return Err("Archiving requires a connected session daemon".into()),
            ["routes", filters @ ..] => {
                let filters: Vec<String> = filters
                    .iter()
                    .map(|item| item.trim().to_ascii_lowercase())
                    .filter(|item| !item.is_empty())
                    .collect();
                let mut routes = selectors.to_vec();
                routes.sort();
                routes.dedup();
                if !filters.is_empty() {
                    routes.retain(|route| {
                        let lower = route.to_ascii_lowercase();
                        filters.iter().all(|term| lower.contains(term))
                    });
                }
                return Ok(ReadOnly(if routes.is_empty() {
                    if filters.is_empty() {
                        "No available model routes. Check /model or refresh the model catalog.".into()
                    } else {
                        format!(
                            "No model routes matched '{}'. Try `/work-mode routes` to see all.",
                            filters.join(" ")
                        )
                    }
                } else {
                    let routes = routes
                        .into_iter()
                        .map(|route| {
                            if route.contains(|ch: char| {
                                ch.is_whitespace() || ch.is_control() || ch == '"'
                            }) {
                                serde_json::Value::String(route).to_string()
                            } else {
                                route
                            }
                        })
                        .collect::<Vec<_>>();
                    format!("Work-mode model routes:\n{}", routes.join("\n"))
                }));
            }
            ["auto" | "single" | "multi" | "team"] => ("mode", args),
            ["set", key, values @ ..] if !values.is_empty() => (*key, values),
            _ => return Err("Usage: /work-mode help".into()),
        };
        let key = key.replace('_', "-");
        let one = || match values {
            [value] => Ok(*value),
            _ => Err(format!("Expected one value for {key}")),
        };
        let integer = || {
            one()?
                .parse::<usize>()
                .map_err(|_| format!("Expected a nonnegative integer for {key}"))
        };
        let route = |value: &str| {
            if selectors.iter().any(|selector| selector == value) {
                Ok(value.to_string())
            } else {
                Err("Not an exact available model route. See /work-mode routes.".to_string())
            }
        };
        let route_list = |values: &[&str]| -> Result<Vec<String>, String> {
            if values == ["clear"] {
                return Ok(Vec::new());
            }
            let mut list = Vec::new();
            for value in values {
                let selector = route(value)?;
                if list.contains(&selector) {
                    return Err("Duplicate model route.".into());
                }
                list.push(selector);
            }
            Ok(list)
        };
        let mut next = self.clone();
        match key.as_str() {
            "mode" => next.mode = one()?.parse()?,
            "profile" => next.profile = one()?.parse()?,
            "lead" => {
                next.lead = match one()? {
                    "current" => None,
                    value => Some(route(value)?),
                }
            }
            "worker-pool" => next.worker_pool = route_list(values)?,
            "worker-substitutes" => match values {
                ["clear"] => next.worker_substitutes.clear(),
                [source, targets @ ..] if !targets.is_empty() => {
                    next.worker_substitutes.retain(|(from, _)| from.as_str() != *source);
                    if targets != ["clear"] {
                        let source = route(source)?;
                        for target in route_list(targets)? {
                            if source == target {
                                return Err("A Worker substitute must be a different route.".into());
                            }
                            next.worker_substitutes.push((source.clone(), target));
                        }
                    }
                }
                _ => return Err("Expected a source route and its approved substitutes.".into()),
            },
            "routing" => next.routing = one()?.parse()?,
            "max-workers" => next.max_workers = integer()?,
            "direct" => next.direct = one()?.parse()?,
            "dynamic-switching" => {
                next.dynamic_switching = one()?
                    .parse()
                    .map_err(|_| "Expected true or false for dynamic-switching")?
            }
            "retries" => next.retries = integer()?,
            "max-handoffs" => next.max_handoffs = integer()?,
            "max-worker-turns" => next.max_worker_turns = integer()?,
            "max-worker-tokens" => {
                next.max_worker_tokens = match one()? {
                    "none" => None,
                    value => Some(value.parse().map_err(
                        |_| "Expected none or a positive integer for max-worker-tokens",
                    )?),
                }
            }
            "billing" => next.billing = one()?.parse()?,
            "fallback-leads" => next.fallback_leads = route_list(values)?,
            "allow-escalation" => {
                next.allow_escalation = one()?
                    .parse()
                    .map_err(|_| "Expected true or false for allow-escalation")?
            }
            _ => return Err("Unknown work-mode setting. See /work-mode help.".into()),
        }
        next.validate()?;
        if next == *self {
            return Ok(ReadOnly(format!("Work mode unchanged.\n{}", self.status())));
        }
        *self = next;
        Ok(Changed(self.status()))
    }

    /// Validate safety-relevant limits even when loaded from a hand-edited file.
    pub fn validate(&self) -> Result<(), String> {
        if self.max_workers == 0 {
            return Err("max-workers must be positive".into());
        }
        if self.max_worker_turns == 0 {
            return Err("max-worker-turns must be positive".into());
        }
        if self.max_worker_tokens == Some(0) {
            return Err("max-worker-tokens must be positive or none".into());
        }
        if [self.max_workers, self.max_worker_turns, self.retries, self.max_handoffs]
            .into_iter()
            .any(|value| i64::try_from(value).is_err())
            || self
                .max_worker_tokens
                .is_some_and(|value| i64::try_from(value).is_err())
        {
            return Err("Work-mode limits must fit in a signed 64-bit TOML integer".into());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_agents_config_and_partial_work_mode_use_legacy_defaults() {
        use crate::AgentsConfig;
        let legacy: AgentsConfig = serde_json::from_str(r#"{"swarm_model":"legacy"}"#).unwrap();
        assert_eq!(legacy.work_mode, WorkModeConfig::default());
        assert_eq!(legacy.swarm_model.as_deref(), Some("legacy"));
        assert_eq!(legacy.work_mode.mode, WorkMode::Auto);
        assert!(legacy.work_mode.dynamic_switching);
        let explicit_team: AgentsConfig =
            serde_json::from_str(r#"{"work_mode":{"mode":"team"}}"#).unwrap();
        assert_eq!(explicit_team.work_mode.mode, WorkMode::Team);
        let partial: AgentsConfig =
            serde_json::from_str(r#"{"work_mode":{"mode":"multi","billing":"subscription-only"}}"#)
                .unwrap();
        assert_eq!(partial.work_mode.mode, WorkMode::Multi);
        assert_eq!(partial.work_mode.billing, WorkBilling::SubscriptionOnly);
        assert_eq!(partial.work_mode.max_workers, 3);
        assert_eq!(partial.work_mode.max_worker_turns, 8);
    }

    #[test]
    fn worker_substitutes_are_directed_and_replaceable() {
        let selectors = ["route-a".into(), "route-b".into(), "route-c".into()];
        let mut config = WorkModeConfig::default();
        let set = ["set", "worker-substitutes", "route-a", "route-b", "route-c"];
        assert!(matches!(config.command(&set, &selectors), Ok(WorkModeCommandResult::Changed(_))));
        let approved = config.clone();
        for invalid in [
            ["set", "worker-substitutes", "route-a", "route-a"],
            ["set", "worker-substitutes", "route-a", "missing"],
        ] {
            assert!(config.command(&invalid, &selectors).is_err());
            assert_eq!(config, approved);
        }
        config.command(&["set", "worker-substitutes", "route-a", "route-c"], &selectors).unwrap();
        assert_eq!(config.worker_substitutes, [("route-a".into(), "route-c".into())]);
        config.command(&["set", "worker-substitutes", "route-a", "clear"], &[]).unwrap();
        assert!(config.worker_substitutes.is_empty());
    }

    #[test]
    fn setters_round_trip_every_field_and_preserve_route_order() {
        let selectors = [
            "openai-oauth@main:future-model".into(),
            "custom:other-model".into(),
        ];
        let mut config = WorkModeConfig::default();
        for input in [
            "multi",
            "set profile quality",
            "set lead openai-oauth@main:future-model",
            "set worker-pool custom:other-model openai-oauth@main:future-model",
            "set routing manual",
            "set max-workers 2",
            "set direct lead-only",
            "set dynamic-switching false",
            "set retries 0",
            "set max-handoffs 3",
            "set max_worker_turns 5",
            "set max-worker-tokens 900",
            "set billing free-only",
            "set fallback-leads custom:other-model",
            "set allow-escalation true",
        ] {
            assert!(
                matches!(
                    config.command(&input.split_whitespace().collect::<Vec<_>>(), &selectors),
                    Ok(WorkModeCommandResult::Changed(_))
                ),
                "{input}"
            );
        }
        assert_eq!(
            config.worker_pool,
            vec![selectors[1].clone(), selectors[0].clone()]
        );
        let serialized = serde_json::to_string(&config).unwrap();
        assert_eq!(
            serde_json::from_str::<WorkModeConfig>(&serialized).unwrap(),
            config
        );
        for input in [
            "set lead current",
            "set worker-pool clear",
            "set max-worker-tokens none",
            "set fallback-leads clear",
        ] {
            config
                .command(&input.split_whitespace().collect::<Vec<_>>(), &selectors)
                .unwrap();
        }
        assert_eq!(config.lead, None);
        assert_eq!(config.max_worker_tokens, None);
        assert!(config.worker_pool.is_empty() && config.fallback_leads.is_empty());
    }

    #[test]
    fn rejects_invalid_settings_without_mutating() {
        let selectors = ["openai-api:future".to_string()];
        let mut config = WorkModeConfig::default();
        for input in [
            "set lead future",
            "set worker-pool openai-api:future bogus",
            "set worker-pool openai-api:future openai-api:future",
            "set max-workers 0",
            "set retries -1",
            "set max-worker-turns 0",
            "set max-worker-tokens 0",
            "set allow-escalation yes",
            "set unknown true",
            "multi extra",
        ] {
            assert!(
                config
                    .command(&input.split_whitespace().collect::<Vec<_>>(), &selectors)
                    .is_err(),
                "{input}"
            );
            assert_eq!(config, WorkModeConfig::default());
        }
    }

    #[test]
    fn routes_command_supports_case_insensitive_filters() {
        let selectors = [
            "https::antigravity:gemini-4-hydrogen-high".to_string(),
            "openai-oauth::openai:gpt-5.4".to_string(),
            "claude-oauth::claude-sonnet-4".to_string(),
        ];
        let mut config = WorkModeConfig::default();
        let Ok(WorkModeCommandResult::ReadOnly(out)) =
            config.command(&["routes", "ANTIGRAVITY", "hydrogen"], &selectors)
        else {
            panic!("expected ReadOnly routes output");
        };
        assert!(out.contains("gemini-4-hydrogen-high"));
        assert!(!out.contains("gpt-5.4"));
        assert!(!out.contains("claude-sonnet-4"));
    }
}
