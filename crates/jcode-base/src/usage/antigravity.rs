//! ACP does not expose a subscription quota. Report measured local turns instead.
use super::{ProviderUsage, attach_activity, auth};
use tokio::task::JoinSet;

pub(super) fn enqueue(tasks: &mut JoinSet<Option<ProviderUsage>>) -> usize {
    if !auth::antigravity::official_cli_available() {
        return 0;
    }
    tasks.spawn_blocking(|| {
        // No credential import, network request or agy subprocess.
        let turns = crate::model_usage::method_usage_counts()
            .ok()
            .map(|counts| counts.get("antigravity").copied().unwrap_or_default());
        let mut report = local_report(turns);
        attach_activity(&mut report, "antigravity");
        Some(report)
    });
    1
}

fn local_report(turns: Option<u64>) -> ProviderUsage {
    let turns = turns.map_or_else(|| "Not measured yet".into(), |n| n.to_string());
    ProviderUsage {
        provider_name: "Antigravity".into(),
        extra_info: vec![
            ("Recorded turns (this machine)".into(), turns),
            (
                "Account quota".into(),
                "Not reported by the Antigravity CLI".into(),
            ),
        ],
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn antigravity_usage_distinguishes_counts_from_unknown_and_quota() {
        for (count, expected) in [(None, "Not measured yet"), (Some(0), "0"), (Some(17), "17")] {
            let report = local_report(count);
            assert_eq!(report.provider_name, "Antigravity");
            assert_eq!(report.extra_info[0].1, expected);
            assert!(report.limits.is_empty());
            assert!(!report.hard_limit_reached);
        }
    }

    #[test]
    fn antigravity_usage_collection_reads_deduplicated_turns_without_calling_agy() {
        let _lock = crate::storage::lock_test_env();
        let home = tempfile::tempdir().unwrap();
        let _home = jcode_env::EnvVarGuard::set("JCODE_HOME", home.path());
        let _cli =
            jcode_env::EnvVarGuard::set("JCODE_ANTIGRAVITY_CLI", std::env::current_exe().unwrap());
        let route = jcode_provider_core::ModelRoute {
            model: "example-gemini".into(),
            provider: "Antigravity".into(),
            api_method: "acp".into(),
            available: true,
            detail: String::new(),
            cheapness: None,
            usage: None,
        };
        for id in ["fixture-1", "fixture-1", "fixture-2"] {
            crate::model_usage::record_turn(id, &route).unwrap();
        }
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(async {
                let mut tasks = JoinSet::new();
                assert_eq!(enqueue(&mut tasks), 1);
                let report = tasks.join_next().await.unwrap().unwrap().unwrap();
                assert_eq!(report.extra_info[0].1, "2");
                assert!(tasks.is_empty());
            });
    }
}
