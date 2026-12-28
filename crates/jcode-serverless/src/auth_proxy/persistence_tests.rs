use super::*;
#[cfg(test)]
mod tests {
    use super::*;

    fn upload(secret: &str) -> VaultImport {
        serde_json::from_value(serde_json::json!({
            "credentials":{"anthropic":secret},
            "routing":{"version":1,"routes":[{"slot":"anthropic","provider":"anthropic","account_key":"claude:personal"}]},
            "oauth_credentials":{"anthropic":{"provider":"anthropic","refresh_token":"refresh-canary","expires_at_unix_ms":1}}
        })).unwrap()
    }

    #[test]
    fn openai_observation_survives_vault_restart_without_gaining_consent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("vault.json");
        let tenant = TenantId::remote("quota-test").unwrap();
        let sample = serde_json::json!({"state":"headroom", "observed_unix_ms":1000, "valid_until_unix_ms":2000});
        let snapshot = serde_json::from_value(serde_json::json!({
            "credentials":{"openai":"secret-canary"},
            "routing":{"version":1,"routes":[{"slot":"openai","provider":"openai",
                "account_key":"openai:personal", "known_available":true, "quota_observation":sample
            }]}
        }))
        .unwrap();
        let vault = TenantSecretVault::open(&path).unwrap();
        vault.import(&tenant, snapshot).unwrap();
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        let policy = restored.routing_snapshot(tenant.as_key());
        assert!(!policy.to_string().contains("secret-canary"));
        let route = &policy["routing"]["routes"][0];
        assert_eq!(route["quota_observation"], sample);
        assert_eq!(route["auto_switch"], false);
        assert_eq!(policy["routing"]["failover_enabled"], false);
    }

    #[test]
    fn legacy_seed_upgrades_and_full_snapshot_restores_policy_revisions_and_origins() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        std::fs::write(&path, r#"{"existing":{"openai":"existing-canary"},"format":{"openai":"format-tenant-canary"}}"#).unwrap();
        let vault = TenantSecretVault::open(&path).unwrap();
        let tenant = TenantId::remote("new-tenant").unwrap();
        vault.import(&tenant, upload("new-canary")).unwrap();
        let policy = vault.routing_snapshot(tenant.as_key());
        let origins = vault.state.read().unwrap().import_origins.clone();
        assert_eq!(
            vault.get("existing", "openai").unwrap().expose(),
            "existing-canary"
        );
        assert!(
            TenantSecretVault::open(&path).is_err(),
            "two processes must not share a snapshot"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        assert_eq!(
            restored.get("format", "openai").unwrap().expose(),
            "format-tenant-canary"
        );
        assert_eq!(
            restored.get("new-tenant", "anthropic").unwrap().expose(),
            "new-canary"
        );
        assert_eq!(
            restored.get("existing", "openai").unwrap().expose(),
            "existing-canary"
        );
        assert_eq!(restored.routing_snapshot("new-tenant"), policy);
        assert_eq!(restored.state.read().unwrap().import_origins, origins);
        assert!(
            restored
                .state
                .read()
                .unwrap()
                .oauth
                .contains_key(&(tenant.as_key().to_string(), "anthropic".to_string()))
        );
        assert!(
            !restored
                .routing_snapshot("new-tenant")
                .to_string()
                .contains("canary")
        );
    }

    #[test]
    fn failed_import_does_not_publish_or_replace_last_durable_snapshot() {
        let directory = tempfile::tempdir().unwrap();
        let parent = directory.path().join("store");
        std::fs::create_dir(&parent).unwrap();
        let path = parent.join("vault.json");
        let vault = TenantSecretVault::open(&path).unwrap();
        let tenant = TenantId::remote("tenant").unwrap();
        vault.import(&tenant, upload("first-canary")).unwrap();
        let revision = vault.routing_snapshot("tenant");
        let displaced = directory.path().join("displaced");
        std::fs::rename(&parent, &displaced).unwrap();
        assert!(vault.import(&tenant, upload("second-canary")).is_err());
        assert_eq!(
            vault.get("tenant", "anthropic").unwrap().expose(),
            "first-canary"
        );
        assert_eq!(vault.routing_snapshot("tenant"), revision);
        std::fs::rename(&displaced, &parent).unwrap();
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        assert_eq!(
            restored.get("tenant", "anthropic").unwrap().expose(),
            "first-canary"
        );
    }

    #[test]
    fn malformed_snapshot_fails_closed_without_secret_diagnostics_or_rewriting_file() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        let raw = r#"{"tenant":{"anthropic":INVALID_SECRET_CANARY}}"#;
        std::fs::write(&path, raw).unwrap();
        let error = TenantSecretVault::open(&path).err().unwrap();
        assert!(!format!("{error:#}").contains("INVALID_SECRET_CANARY"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
    }

    #[test]
    fn concurrent_tenant_imports_are_all_present_after_restart() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("vault.json");
        let vault = TenantSecretVault::open(&path).unwrap();
        let threads: Vec<_> = (0..8)
            .map(|index| {
                let vault = vault.clone();
                std::thread::spawn(move || {
                    let tenant = TenantId::remote(format!("tenant-{index}")).unwrap();
                    vault
                        .import(&tenant, upload(&format!("canary-{index}")))
                        .unwrap();
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        drop(vault);
        let restored = TenantSecretVault::open(&path).unwrap();
        for index in 0..8 {
            assert_eq!(
                restored
                    .get(&format!("tenant-{index}"), "anthropic")
                    .unwrap()
                    .expose(),
                format!("canary-{index}")
            );
        }
    }
}
