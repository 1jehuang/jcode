//! Snapshot local routing without changing the credential-to-slot mapping.
use super::*;
use crate::auth::account_pool::{AccountPool, default_member};
use jcode_provider_core::{
    AccountQuota, QuotaObservation, VaultAccountRoute, VaultRoutingManifest,
};
use std::collections::BTreeMap;

pub(super) fn collect(
    credentials: &HashMap<String, String>,
    vault_keys: &[String],
    api_slots: &std::collections::HashSet<String>,
) -> VaultRoutingManifest {
    // The grant is often prepared in a fresh process before MultiProvider or
    // the first background usage poll. Include known limits in its fingerprint.
    crate::usage::hydrate_persisted_account_usage();
    let pool = AccountPool::load();
    let mut slots: Vec<_> = credentials.keys().cloned().collect();
    slots.sort_by_key(|slot| slot_order(slot));
    let accounts: Vec<_> = slots
        .into_iter()
        .zip(vault_keys)
        .map(|(slot, key)| {
            let is_api = api_slots.contains(&slot);
            (slot, key.clone(), is_api)
        })
        .collect();
    let mut routing = build(
        &pool,
        &accounts,
        crate::config::config()
            .provider
            .same_provider_account_failover,
        account_status,
    );
    // Bind the same masked identity as the computer usage report by pool
    // key, not by slot position. Do not send labels as display fallbacks.
    for login in crate::auth::account_pool::oauth_logins() {
        let key = crate::auth::account_pool::account_key(login.provider, Some(&login.label));
        let mask = crate::auth::account_store::masked_account_name(login.email.as_deref());
        if jcode_provider_core::account_routing::valid_masked_email(&mask)
            && let Some(route) = routing
                .routes
                .iter_mut()
                .find(|route| route.account_key == key)
        {
            route.masked_email = Some(mask);
        }
    }
    routing
}

pub(super) fn account_status(key: &str) -> VaultAccountRoute {
    use crate::usage::MultiAccountProviderKind as Kind;
    let mut status = VaultAccountRoute {
        unavailable_until_unix_ms:
            crate::provider::models::provider_unavailable_until_unix_ms_for_pool_key(key),
        ..Default::default()
    };
    let label = match key.split_once(':') {
        Some(("claude", label)) => label,
        Some(("openai", label)) => {
            if let Some(sample) = crate::usage::openai_quota_observation(label) {
                status.set_quota_observation(sample);
            }
            return status;
        }
        _ => return status,
    };
    let kind = Kind::Anthropic;
    let reset_unix_ms = crate::usage::account_exhaustion_reset_unix_ms(kind, label);
    status.set_quota(
        if reset_unix_ms.is_some() || crate::usage::account_known_exhausted(kind, label) {
            AccountQuota::Exhausted { reset_unix_ms }
        } else if crate::auth::account_pool::has_known_headroom(kind, label) {
            AccountQuota::Headroom
        } else {
            AccountQuota::Unknown
        },
    );
    status
}

/// An interactive relay can outlive the grant upload and share usage with a
/// different process. Refresh evidence only, never re-upload slots or tokens.
pub(super) fn turn_quota(keys: &[String]) -> BTreeMap<String, QuotaObservation> {
    if !keys.iter().any(|k| k.starts_with("openai:")) {
        return BTreeMap::new();
    }
    crate::usage::hydrate_openai_quota();
    keys.iter()
        .filter_map(|key| {
            let label = key.strip_prefix("openai:")?;
            Some((key.clone(), crate::usage::openai_quota_observation(label)?))
        })
        .collect()
}

fn build(
    pool: &AccountPool,
    accounts: &[(String, String, bool)],
    failover_enabled: bool,
    status: impl Fn(&str) -> VaultAccountRoute,
) -> VaultRoutingManifest {
    let keyed: Vec<_> = accounts
        .iter()
        .map(|(_, key, is_api)| (key.clone(), default_member(key, *is_api)))
        .collect();
    let (members, manual) = pool.partition(&keyed);
    // Vector order is the exact local partition order. Priority remains the
    // user's tier, with ties resolved by this stable order, not slot numbers.
    let mut seen = std::collections::HashSet::new();
    let routes = members
        .into_iter()
        .chain(manual)
        .filter(|key| seen.insert(*key))
        .flat_map(|key| {
            accounts
                .iter()
                .filter(move |(_, candidate, _)| candidate == key)
        })
        .map(|(slot, key, is_api)| VaultAccountRoute {
            slot: slot.clone(),
            account_key: key.to_owned(),
            provider: slot.split('#').next().unwrap_or(slot).to_owned(),
            priority: pool.priority(key),
            auto_switch: pool.is_member(key, default_member(key, *is_api)),
            ..status(key)
        })
        .collect();
    VaultRoutingManifest {
        version: 1,
        failover_enabled,
        routes,
    }
}

pub(super) fn fingerprint(
    gateway_url: &str,
    account_token: &str,
    provider: &str,
    credentials: &HashMap<String, String>,
    routing: &VaultRoutingManifest,
) -> serde_json::Result<String> {
    use sha2::{Digest, Sha256};
    let mut hash = Sha256::new();
    // Separate namespace guarantees grants cached before policy support miss.
    hash.update(b"serverless-routing-v2-oauth-lifecycle\0");
    hash.update(grant_cache_fingerprint(
        gateway_url,
        account_token,
        provider,
        credentials,
    ));
    hash.update(serde_json::to_vec(routing)?);
    Ok(format!("{:x}", hash.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn accounts() -> Vec<(String, String, bool)> {
        vec![
            ("anthropic".into(), "claude:a".into(), false),
            ("anthropic#2".into(), "claude:b".into(), false),
            ("anthropic#3".into(), "anthropic-api".into(), true),
        ]
    }

    #[test]
    fn mobile_masks_follow_the_personal_first_route_not_the_active_upload_slot() {
        use crate::auth::codex;
        use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
        let _home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let account = |label: &str, plan: &str, email: &str| {
            let claims =
                serde_json::json!({"https://api.openai.com/auth":{"chatgpt_plan_type":plan}});
            codex::OpenAiAccount {
                record_id: None,
                label: label.into(),
                email: Some(email.into()),
                id_token: Some(format!(
                    "header.{}.signature",
                    URL_SAFE_NO_PAD.encode(claims.to_string())
                )),
                access_token: format!("test-{label}"),
                refresh_token: String::new(),
                account_id: None,
                expires_at: None,
            }
        };
        codex::save_auth_file(&codex::JcodeOpenAiAuthFile {
            active_openai_account: Some("openai-1".into()),
            openai_accounts: vec![
                account("openai-1", "enterprise", "work@office.test"),
                account("openai-2", "plus", "personal@example.test"),
            ],
        })
        .unwrap();
        let upload = || {
            collect(
                &HashMap::from([
                    ("openai".into(), "first".into()),
                    ("openai#2".into(), "second".into()),
                ]),
                &["openai:openai-1".into(), "openai:openai-2".into()],
                &Default::default(),
            )
        };
        let mut m = upload();
        let first = |m: &VaultRoutingManifest| {
            let route = m.ordered_failover_routes(0)[0];
            (route.slot.clone(), route.masked_email.clone().unwrap())
        };
        assert_eq!(first(&m), ("openai#2".into(), "p***l@example.test".into()));
        let wire = serde_json::to_string(&m).unwrap();
        assert!(!wire.contains("personal@") && !wire.contains("work@"));
        m.routes
            .iter_mut()
            .find(|r| r.slot == "openai#2")
            .unwrap()
            .known_exhausted = true;
        assert_eq!(first(&m), ("openai".into(), "w***k@office.test".into()));
        let mut pool = AccountPool::default();
        pool.set_priority("openai:openai-1", 0);
        pool.save().unwrap();
        assert_eq!(first(&upload()), first(&m));
    }

    #[test]
    fn durable_weekly_only_observation_reaches_bootstrap_and_live_turn_unchanged() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let observed = now - 30_000;
        let keys = [
            "openai:desktop-weekly".to_string(),
            "openai-api".to_string(),
        ];
        let observation = QuotaObservation::Headroom {
            observed_unix_ms: observed,
            valid_until_unix_ms: now + 60_000,
        };
        let data = serde_json::json!({ "label:desktop-weekly": {
            "observed_unix_us": observed * 1_000, "headroom_until_unix_ms": now + 60_000
        }, "label:not-uploaded": { "observed_unix_us": observed * 1_000, "headroom_until_unix_ms": now + 60_000 } });
        let path = crate::storage::jcode_dir()
            .unwrap()
            .join("openai_quota.json");
        crate::storage::write_json_secret(&path, &data).unwrap();
        let creds = HashMap::from([
            ("openai".into(), "secret1".into()),
            ("openai#2".into(), "secret2".into()),
        ]);
        let manifest = collect(&creds, &keys, &["openai#2".into()].into_iter().collect());
        let first = &manifest.routes[0];
        assert_eq!(first.account_key, keys[0]);
        assert_eq!(first.quota_observation, Some(observation));
        assert!(first.known_available && !first.known_exhausted);
        assert_eq!(
            turn_quota(&keys),
            BTreeMap::from([(keys[0].clone(), observation)])
        );
        let mut updated = data;
        updated["label:desktop-weekly"] =
            serde_json::json!({"observed_unix_us": now * 1_000, "reset_unix_ms": now + 3600_000});
        crate::storage::write_json_secret(&path, &updated).unwrap();
        let live = turn_quota(&keys);
        assert_eq!(
            live[&keys[0]],
            QuotaObservation::Exhausted {
                observed_unix_ms: now,
                reset_unix_ms: now + 3600_000
            }
        );
        assert_ne!(
            manifest,
            collect(&creds, &keys, &["openai#2".into()].into_iter().collect())
        );
    }

    #[test]
    fn mixed_client_evidence_keeps_the_probe_time_across_bootstrap_and_turns() {
        let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let path = sandbox.root().join("openai_quota.json");
        let receipts = sandbox.root().join("openai_quota_receipts_v1.json");
        let keys = ["openai:mixed-weekly".to_string(), "openai-api".to_string()];
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let proof = QuotaObservation::Headroom {
            observed_unix_ms: now - 45_000,
            valid_until_unix_ms: now + 60_000,
        };
        let stored = serde_json::json!({"label:mixed-weekly": {
            "observed_unix_us": (now - 45_000) * 1000, "reset_unix_ms": null,
            "headroom_until_unix_ms": now + 60_000
        }});
        crate::storage::write_json_secret(&receipts, &stored).unwrap();
        let rewrite = |observed: u64, reset: Option<u64>| {
            let row = serde_json::json!({"label:mixed-weekly": {
                "observed_unix_us": observed * 1000, "reset_unix_ms": reset
            }});
            crate::storage::write_json_secret(&path, &row).unwrap();
        };
        rewrite(now - 30_000, None);
        let credentials = HashMap::from([
            ("openai".into(), "subscription-fixture".into()),
            ("openai#2".into(), "metered-fixture".into()),
        ]);
        let manifest = collect(
            &credentials,
            &keys,
            &["openai#2".into()].into_iter().collect(),
        );
        assert_eq!(manifest.routes[0].quota_observation, Some(proof));
        rewrite(now - 10_000, None);
        assert_eq!(
            turn_quota(&keys),
            BTreeMap::from([(keys[0].clone(), proof)])
        );
        rewrite(now - 5_000, Some(now + 120_000));
        let wall = QuotaObservation::Exhausted {
            observed_unix_ms: now - 5_000,
            reset_unix_ms: now + 120_000,
        };
        assert_eq!(turn_quota(&keys)[&keys[0]], wall);
        rewrite(now, None);
        assert_eq!(turn_quota(&keys).get(&keys[0]), Some(&wall));
    }

    #[test]
    fn first_hop_bootstrap_uses_a_dated_quota_before_a_local_provider_exists() {
        let _sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
        let now = chrono::Utc::now();
        let reset = now + chrono::Duration::hours(1);
        let persisted = serde_json::json!({"label:boot-spent": {"last_good": {
            "fetched_unix_ms": now.timestamp_millis() - 3_600_000,
            "five_hour":1.0, "five_hour_resets_at":reset.to_rfc3339(),
            "seven_day":0.2, "seven_day_resets_at":(now + chrono::Duration::days(4)).to_rfc3339(),
            "extra_usage_enabled":false
        }}});
        crate::usage::import_limits_snapshot(&serde_json::to_vec(&persisted).unwrap());
        let keys = ["claude:boot-spent".into(), "claude:boot-ready".into()];
        let manifest = collect(
            &HashMap::from([
                ("anthropic".into(), "a".into()),
                ("anthropic#2".into(), "b".into()),
            ]),
            &keys,
            &Default::default(),
        );
        let order = |at| {
            manifest
                .ordered_failover_routes(at)
                .into_iter()
                .map(|route| route.account_key.as_str())
                .collect::<Vec<_>>()
        };
        assert_eq!(order(now.timestamp_millis() as u64), ["claude:boot-ready"]);
        assert_eq!(
            order(reset.timestamp_millis() as u64 - 1),
            ["claude:boot-ready"]
        );
        assert_eq!(
            order(reset.timestamp_millis() as u64),
            ["claude:boot-spent", "claude:boot-ready"]
        );
        let selected = super::super::routing_catalog::initial_selection("anthropic", &keys);
        assert_eq!(selected.account_label().as_deref(), Some("boot-ready"));
    }

    #[test]
    fn metered_keys_stay_manual_unless_explicitly_opted_in() {
        let mut pool = AccountPool::default();
        let manifest = build(&pool, &accounts(), true, |_| Default::default());
        assert!(
            !manifest
                .routes
                .iter()
                .find(|r| r.account_key == "anthropic-api")
                .unwrap()
                .auto_switch
        );
        pool.members.push("anthropic-api".into());
        let manifest = build(&pool, &accounts(), true, |_| Default::default());
        assert!(
            manifest
                .routes
                .iter()
                .find(|r| r.account_key == "anthropic-api")
                .unwrap()
                .auto_switch
        );
        pool.excluded.push("anthropic-api".into());
        pool.excluded.push("claude:a".into());
        let manifest = build(&pool, &accounts(), true, |_| Default::default());
        assert!(
            manifest
                .routes
                .iter()
                .filter(|r| r.account_key != "claude:b")
                .all(|r| !r.auto_switch)
        );
    }

    #[test]
    fn manifest_preserves_partition_priority_order_and_slot_identity() {
        let mut pool = AccountPool::default();
        pool.members = vec!["claude:b".into(), "claude:a".into()];
        pool.set_priority("claude:a", 4);
        pool.set_priority("claude:b", 4);
        let manifest = build(&pool, &accounts(), true, |_| Default::default());
        assert_eq!(manifest.routes[0].account_key, "claude:b");
        assert_eq!(manifest.routes[0].slot, "anthropic#2");
        assert_eq!(manifest.routes[0].priority, 4);
        pool.set_priority("claude:a", 0);
        let manifest = build(&pool, &accounts(), true, |_| Default::default());
        assert_eq!(manifest.routes[0].account_key, "claude:a");
        assert_eq!(manifest.routes[0].slot, "anthropic");
    }

    #[test]
    fn snapshot_carries_disabled_failover_quota_and_absolute_cooldown() {
        let manifest = build(&AccountPool::default(), &accounts(), false, |key| {
            if key == "claude:a" {
                VaultAccountRoute {
                    known_exhausted: true,
                    unavailable_until_unix_ms: Some(123456789),
                    ..Default::default()
                }
            } else {
                VaultAccountRoute {
                    known_available: true,
                    ..Default::default()
                }
            }
        });
        assert!(!manifest.failover_enabled);
        let route = manifest
            .routes
            .iter()
            .find(|r| r.account_key == "claude:a")
            .unwrap();
        assert!(route.known_exhausted);
        assert!(!route.known_available);
        assert_eq!(route.unavailable_until_unix_ms, Some(123456789));
    }

    #[test]
    fn shared_pool_key_keeps_oauth_and_metered_slots_distinct() {
        let accounts = vec![
            ("gemini".into(), "gemini".into(), false),
            ("gemini#2".into(), "gemini".into(), true),
        ];
        let manifest = build(&AccountPool::default(), &accounts, true, |_| {
            Default::default()
        });
        assert_eq!(manifest.routes.len(), 2);
        assert!(manifest.routes[0].auto_switch);
        assert!(!manifest.routes[1].auto_switch);
        assert_eq!(manifest.routes[1].slot, "gemini#2");
    }

    #[tokio::test]
    async fn auth_exchange_uploads_routing_and_legacy_omits_it() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for include_routing in [false, true] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let server = tokio::spawn(async move {
                if include_routing {
                    let (mut health_socket, _) = listener.accept().await.unwrap();
                    let mut request = Vec::new();
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        let mut buffer = [0; 4096];
                        let n = health_socket.read(&mut buffer).await.unwrap();
                        assert!(n > 0);
                        request.extend_from_slice(&buffer[..n]);
                    }
                    assert!(request.starts_with(b"GET /health "));
                    let health = r#"{"capabilities":["account_routing.v1"]}"#;
                    health_socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{health}", health.len()).as_bytes()).await.unwrap();
                }
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let body = loop {
                    let mut buffer = [0; 4096];
                    let n = socket.read(&mut buffer).await.unwrap();
                    assert!(n > 0);
                    request.extend_from_slice(&buffer[..n]);
                    if let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") {
                        let headers = String::from_utf8_lossy(&request[..end]);
                        let length: usize = headers
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().unwrap())
                            })
                            .unwrap();
                        if request.len() >= end + 4 + length {
                            break serde_json::from_slice::<serde_json::Value>(
                                &request[end + 4..end + 4 + length],
                            )
                            .unwrap();
                        }
                    }
                };
                let response = r#"{"tenant_id":"tenant","provider":"anthropic","grant":"test-grant","expires_in":3600}"#;
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len()).as_bytes()).await.unwrap();
                body
            });
            let manifest = build(&AccountPool::default(), &accounts(), false, |_| {
                Default::default()
            });
            if include_routing {
                exchange_grant_with_routing(
                    &url,
                    "account",
                    "anthropic",
                    HashMap::new(),
                    Some(manifest.clone()),
                )
                .await
                .unwrap();
            } else {
                exchange_grant(&url, "account", "anthropic", HashMap::new())
                    .await
                    .unwrap();
            }
            let body = server.await.unwrap();
            assert_eq!(body["account_token"], "account");
            if include_routing {
                assert_eq!(body["routing"], serde_json::to_value(manifest).unwrap());
            } else {
                assert!(body.get("routing").is_none());
            }
        }
    }

    #[test]
    fn every_routing_policy_change_invalidates_cached_grant() {
        let accounts = accounts();
        let manifest = build(&AccountPool::default(), &accounts, true, |_| {
            Default::default()
        });
        let credentials = HashMap::from([("anthropic".into(), "unchanged-secret".into())]);
        let fingerprint = |routing: &VaultRoutingManifest| {
            super::fingerprint("https://x", "account", "anthropic", &credentials, routing).unwrap()
        };
        let before = fingerprint(&manifest);
        assert_ne!(
            before,
            grant_cache_fingerprint("https://x", "account", "anthropic", &credentials)
        );
        let mut changes = Vec::new();
        let mut changed = manifest.clone();
        changed.failover_enabled = false;
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].auto_switch = false;
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes.swap(0, 1);
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].priority += 1;
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].known_exhausted = true;
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].quota_reset_unix_ms = Some(1234);
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].known_available = true;
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].quota_observation = Some(QuotaObservation::Headroom {
            observed_unix_ms: 1,
            valid_until_unix_ms: 10,
        });
        changes.push(changed);
        let mut changed = manifest.clone();
        changed.routes[0].unavailable_until_unix_ms = Some(1234);
        changes.push(changed);
        for changed in changes {
            let changed_fingerprint = fingerprint(&changed);
            assert_ne!(before, changed_fingerprint);
            let cached = CachedGrant {
                fingerprint: before.clone(),
                expires_at: 99999,
                exchange: GrantExchange {
                    tenant_id: "tenant".into(),
                    provider: "anthropic".into(),
                    grant: "cached".into(),
                    expires_in: 3600,
                    imported_providers: 0,
                    stored_providers: vec![],
                },
            };
            assert!(cached_grant_if_fresh(cached, &changed_fingerprint, 0).is_none());
        }
    }
}
