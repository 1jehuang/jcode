#[test]
fn cloud_record_ids_are_local_and_only_proven_lineage_keeps_them() {
    for provider in [TransferProvider::OpenAi, TransferProvider::Claude] {
        for scenario in ["identity", "same-grant", "baseline", "unproven"] {
            let home = tempfile::tempdir().unwrap();
            let mut envelope: Value =
                serde_json::from_slice(&cloud_fixture(provider, "selected")).unwrap();
            if scenario != "identity" {
                for key in ["account_id", "email", "id_token"] {
                    envelope["credential"].as_object_mut().unwrap().remove(key);
                }
            }
            import_cloud_at(
                home.path(),
                provider,
                "selected",
                &serde_json::to_vec(&envelope).unwrap(),
            )
            .unwrap();
            let path = home.path().join(provider.store_name());
            let (accounts, _, access, refresh) = cloud_keys(provider);
            let mut store: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            let local_id = uuid::Uuid::new_v4().to_string();
            store[accounts][0]["record_id"] = json!(local_id);
            fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
            let original =
                export_cloud_account_at(home.path(), provider, Some("selected")).unwrap();
            let exported: Value = serde_json::from_slice(original.as_bytes()).unwrap();
            assert!(
                exported["credential"].get("record_id").is_none(),
                "local row identity must not be exported"
            );
            envelope["credential"]["record_id"] = json!(local_id);
            envelope["credential"][access] = json!("replacement-access");
            if scenario != "same-grant" {
                envelope["credential"][refresh] = json!("replacement-refresh");
            }
            let returned = serde_json::to_vec(&envelope).unwrap();
            if scenario == "baseline" {
                import_cloud_return_at(home.path(), provider, "selected", &returned, &original)
                    .unwrap();
            } else {
                import_cloud_handoff_at(home.path(), provider, "selected", &returned).unwrap();
            }
            let stored: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            if matches!(scenario, "identity" | "unproven") {
                assert!(stored[accounts][0].get("record_id").is_none());
            } else {
                assert_eq!(
                    stored[accounts][0]["record_id"].as_str(),
                    Some(local_id.as_str())
                );
            }
        }
    }
}

fn cloud_replacement_rebinds_only_transferred_session(provider: TransferProvider) {
    use crate::auth::account_pins;
    use sha2::{Digest, Sha256};

    let _home = account_pins::tests::TestHome::new();
    let home = crate::storage::jcode_dir().unwrap();
    let original = cloud_fixture(provider, "selected");
    import_cloud_handoff_at(&home, provider, "selected", &original).unwrap();
    let old_pin = match provider {
        TransferProvider::OpenAi => account_pins::openai_pin("selected"),
        TransferProvider::Claude => account_pins::claude_pin("selected"),
    }
    .unwrap();
    assert!(old_pin.record_id.is_some());
    let old_payload = account_pins::export_cloud_pin(provider, &old_pin).unwrap();
    let old_fingerprint = format!("{:x}", Sha256::digest(old_payload.as_bytes()));
    let (_, _, access, refresh) = cloud_keys(provider);
    let replacement = revised(
        &revised(&original, access, json!("replacement-access")),
        refresh,
        json!("replacement-refresh"),
    );
    import_cloud_handoff_at(&home, provider, "selected", &replacement).unwrap();

    let old_resolution = match provider {
        TransferProvider::OpenAi => account_pins::resolve_openai(&old_pin),
        TransferProvider::Claude => account_pins::resolve_claude(&old_pin),
    };
    assert!(old_resolution.is_err(), "same profile must not authorize a new login");
    assert!(account_pins::export_cloud_pin(provider, &old_pin).is_err());
    assert!(account_pins::rebind_cloud_pin(provider, "selected", &old_fingerprint).is_err());

    let payload = export_cloud_account_at(&home, provider, Some("selected")).unwrap();
    let fingerprint = format!("{:x}", Sha256::digest(payload.as_bytes()));
    let rebound = account_pins::rebind_cloud_pin(provider, "selected", &fingerprint).unwrap();
    assert_eq!(rebound.identity, old_pin.identity);
    assert!(rebound.record_id.is_some());
    assert_ne!(rebound.record_id, old_pin.record_id);
    let access_token = match provider {
        TransferProvider::OpenAi => account_pins::load_openai(&rebound).unwrap().0.access_token,
        TransferProvider::Claude => account_pins::load_claude(&rebound).unwrap().0.access_token,
    };
    assert_eq!(access_token, "replacement-access");
}

#[test]
fn cloud_openai_replacement_requires_checked_session_rebind() {
    cloud_replacement_rebinds_only_transferred_session(TransferProvider::OpenAi);
}

#[test]
fn cloud_claude_replacement_requires_checked_session_rebind() {
    cloud_replacement_rebinds_only_transferred_session(TransferProvider::Claude);
}

#[test]
fn new_cloud_accounts_do_not_accept_a_foreign_record_id() {
    for provider in [TransferProvider::OpenAi, TransferProvider::Claude] {
        let home = tempfile::tempdir().unwrap();
        let bytes = revised(
            &cloud_fixture(provider, "selected"),
            "record_id",
            json!(uuid::Uuid::new_v4().to_string()),
        );
        import_cloud_at(home.path(), provider, "selected", &bytes).unwrap();
        let stored: Value =
            serde_json::from_slice(&fs::read(home.path().join(provider.store_name())).unwrap())
                .unwrap();
        assert!(stored[cloud_keys(provider).0][0].get("record_id").is_none());
    }
}
