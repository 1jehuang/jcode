use super::*;
use crate::auth::{account_pins, claude};

fn fixture() -> (crate::auth::test_sandbox::AuthTestSandbox, AccountPin) {
    let home = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let label = claude::upsert_account(claude::AnthropicAccount {
        record_id: None,
        label: "local".into(),
        access: "private-source-access".into(),
        refresh: "private-source-refresh".into(),
        expires: i64::MAX,
        email: Some("local@example.invalid".into()),
        subscription_type: Some("max".into()),
        scopes: vec![],
    })
    .unwrap();
    let pin = account_pins::claude_pin(&label).unwrap();
    save(
        &claude::load_auth_file().unwrap(),
        &Bindings::from([("a".repeat(64), pin.clone())]),
    )
    .unwrap();
    (home, pin)
}

#[test]
fn local_read_hydrates_proofs_but_generic_serde_and_forged_writes_do_not_transfer_them() {
    let (_home, pin) = fixture();
    let local = claude::load_auth_file().unwrap();
    assert_eq!(
        local.source_bindings.values().next().unwrap().record_id,
        pin.record_id
    );
    let public = serde_json::to_value(&local).unwrap();
    assert!(public.get(FIELD).is_none());
    let mut inbound = public;
    inbound[FIELD] = serde_json::json!({"forged":"not even a pin"});
    let mut generic: JcodeAuthFile = serde_json::from_value(inbound).unwrap();
    assert!(generic.source_bindings.is_empty());
    generic.source_bindings.insert("b".repeat(64), pin);
    claude::save_auth_file(&generic).unwrap();
    let restarted = claude::load_auth_file().unwrap();
    assert_eq!(restarted.source_bindings.len(), 1);
    assert!(restarted.source_bindings.contains_key(&"a".repeat(64)));
}

#[test]
fn local_mutators_keep_bindings_and_retire_removed_or_replaced_records() {
    for mutation in [
        "rename", "tokens", "profile", "select", "upsert", "remove", "clear", "replace",
    ] {
        let (_home, pin) = fixture();
        let stale = claude::load_auth_file().unwrap();
        match mutation {
            "rename" => {
                claude::rename_account(&pin.label, "claude-renamed").unwrap();
            }
            "tokens" => {
                claude::update_account_tokens(&pin.label, "new-access", "new-refresh", i64::MAX)
                    .unwrap()
            }
            "profile" => claude::update_account_profile_metadata(
                &pin.label,
                Some("local@example.invalid".into()),
                Some("pro".into()),
            )
            .unwrap(),
            "select" => claude::set_active_account(&pin.label).unwrap(),
            "upsert" => {
                claude::upsert_account(stale.anthropic_accounts[0].clone()).unwrap();
            }
            "clear" => {
                claude::clear_accounts().unwrap();
            }
            "remove" | "replace" => {
                claude::remove_account(&pin.label).unwrap();
                if mutation == "replace" {
                    let mut replacement = stale.anthropic_accounts[0].clone();
                    replacement.record_id = None;
                    let label = claude::upsert_account(replacement).unwrap();
                    assert_ne!(
                        account_pins::claude_pin(&label).unwrap().record_id,
                        pin.record_id
                    );
                }
            }
            _ => unreachable!(),
        }
        let restarted = claude::load_auth_file().unwrap();
        assert_eq!(
            restarted
                .source_bindings
                .get(&"a".repeat(64))
                .unwrap()
                .record_id,
            pin.record_id
        );
        if ["remove", "clear", "replace"].contains(&mutation) {
            assert!(account_pins::load_claude(&pin).is_err());
            let before = std::fs::read(jcode_path().unwrap()).unwrap();
            assert!(
                claude::save_auth_file(&stale).is_err(),
                "stale snapshot revived {mutation}"
            );
            assert_eq!(std::fs::read(jcode_path().unwrap()).unwrap(), before);
        } else {
            assert!(account_pins::load_claude(&pin).is_ok(), "{mutation}");
        }
    }
}

#[test]
fn malformed_local_proof_state_blocks_reads_writes_and_exports() {
    use crate::auth::transfer::{self, TransferProvider};
    let (_home, _) = fixture();
    let local = claude::load_auth_file().unwrap();
    let mut value = serde_json::to_value(&local).unwrap();
    for malformed in [
        serde_json::json!(null),
        serde_json::json!([]),
        serde_json::json!({"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":"private-sensitive-marker"}),
        serde_json::json!({"bad-key":{}}),
        serde_json::json!({"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa":{"label":"claude-otter","identity":"x","record_id":null}}),
    ] {
        value[FIELD] = malformed;
        crate::storage::write_json_secret(&jcode_path().unwrap(), &value).unwrap();
        let before = std::fs::read(jcode_path().unwrap()).unwrap();
        let error = claude::load_auth_file().unwrap_err().to_string();
        assert!(!error.contains("private-sensitive-marker"));
        assert!(claude::save_auth_file(&local).is_err());
        assert!(transfer::export_local(TransferProvider::Claude).is_err());
        assert!(
            transfer::export_cloud_local(
                TransferProvider::Claude,
                Some(&local.anthropic_accounts[0].label)
            )
            .is_err()
        );
        assert_eq!(std::fs::read(jcode_path().unwrap()).unwrap(), before);
    }
}

#[cfg(unix)]
#[test]
fn transfers_exclude_private_proofs_and_cloud_writes_preserve_local_retirement() {
    use crate::auth::transfer::{self, TransferProvider};
    let (home, pin) = fixture();
    let before = claude::load_auth_file().unwrap().source_bindings;
    let public = transfer::export_local(TransferProvider::Claude).unwrap();
    let cloud = transfer::export_cloud_local(TransferProvider::Claude, Some(&pin.label)).unwrap();
    for payload in [public.as_bytes(), cloud.as_bytes()] {
        let text = std::str::from_utf8(payload).unwrap();
        assert!(!text.contains(FIELD));
        assert!(!text.contains(&"a".repeat(64)));
        assert!(!text.contains(pin.record_id.as_deref().unwrap()));
    }
    let remote = tempfile::tempdir().unwrap();
    transfer::import_at(remote.path(), TransferProvider::Claude, public.as_bytes()).unwrap();
    let imported: Value = crate::storage::read_json(&remote.path().join("auth.json")).unwrap();
    assert!(bindings(&imported).unwrap().is_empty());
    let mut incoming: Value = serde_json::from_slice(cloud.as_bytes()).unwrap();
    incoming["credential"][FIELD] = serde_json::json!({"forged":"ignored"});
    incoming["credential"]["record_id"] = serde_json::json!(uuid::Uuid::new_v4().to_string());
    transfer::import_cloud_handoff_at(
        home.root(),
        TransferProvider::Claude,
        &pin.label,
        &serde_json::to_vec(&incoming).unwrap(),
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&claude::load_auth_file().unwrap().source_bindings).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    assert_eq!(
        account_pins::claude_pin(&pin.label).unwrap().record_id,
        pin.record_id
    );
    // Equal profile hints are not a grant lineage proof for a cloud replacement.
    incoming["credential"]["access"] = "replacement-access".into();
    incoming["credential"]["refresh"] = "replacement-refresh".into();
    transfer::import_cloud_handoff_at(
        home.root(),
        TransferProvider::Claude,
        &pin.label,
        &serde_json::to_vec(&incoming).unwrap(),
    )
    .unwrap();
    let restarted = claude::load_auth_file().unwrap();
    assert_eq!(
        serde_json::to_value(&restarted.source_bindings).unwrap(),
        serde_json::to_value(&before).unwrap()
    );
    assert!(account_pins::load_claude(&pin).is_err());
    assert_ne!(
        account_pins::claude_pin(&pin.label).unwrap().record_id,
        pin.record_id
    );
}
