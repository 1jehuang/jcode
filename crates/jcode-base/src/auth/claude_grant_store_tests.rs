use super::*;

fn credentials(access: &str, refresh: &str) -> ClaudeCredentials {
    ClaudeCredentials {
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at: i64::MAX,
        scopes: Vec::new(),
        subscription_type: None,
    }
}

fn fixture() -> (
    crate::auth::account_pins::tests::TestHome,
    Source,
    PathBuf,
    serde_json::Value,
) {
    let home = crate::auth::account_pins::tests::TestHome::new();
    let source = Source::Other(ExternalAuthSource::OpenClaw);
    let path = source.path().unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let members = serde_json::json!({"profiles": {
        "anthropic:a":{"type":"oauth", "access":"a-access", "refresh":"same-refresh", "expires":i64::MAX},
        "anthropic:b":{"type":"oauth", "access":"b-access", "refresh":"same-refresh", "expires":i64::MAX}
    }});
    std::fs::write(&path, members.to_string()).unwrap();
    crate::config::Config::allow_external_auth_source_for_path(source.id(), &path).unwrap();
    (home, source, path, members)
}

fn rotation(refresh: &str) -> Rotation {
    Rotation {
        tokens: OAuthTokens {
            access_token: format!("{refresh}-access"),
            refresh_token: refresh.into(),
            expires_at: i64::MAX,
            id_token: None,
            scopes: vec![],
        },
        saved_pin: None,
    }
}

#[test]
fn legacy_rotation_migrates_only_through_a_current_approved_exact_grant_witness() {
    let (_home, source, foreign, mut members) = fixture();
    let a = credentials("a-access", "same-refresh");
    let b = credentials("b-access", "same-refresh");
    let stored = BTreeMap::from([(source_key(source, &a).unwrap(), rotation("successor"))]);
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    let (selected, proof) = resolve(source, b.clone()).unwrap();
    assert_eq!(selected.refresh_token, "successor");
    assert!(
        rotations()
            .unwrap()
            .contains_key(&grant_key("same-refresh").unwrap())
    );
    members["profiles"]
        .as_object_mut()
        .unwrap()
        .remove("anthropic:a");
    std::fs::write(foreign, members.to_string()).unwrap();
    let (selected, _) = resolve(source, b).unwrap();
    assert_eq!(selected.refresh_token, "successor");
    let ClaudeRefreshSource::External(proof) = proof else {
        panic!("external proof missing")
    };
    assert_eq!(proof.reload().unwrap().refresh_token, "successor");
    assert!(resolve(source, a).is_err());
}

#[test]
fn opaque_or_conflicting_legacy_rotations_are_not_guessed_from_profile_or_expiry() {
    let (_home, source, foreign, mut members) = fixture();
    let a = credentials("a-access", "same-refresh");
    let b = credentials("b-access", "same-refresh");
    let mut stored = BTreeMap::from([(
        source_key(source, &a).unwrap(),
        rotation("unknown-successor"),
    )]);
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    let original = members.clone();
    members["profiles"]
        .as_object_mut()
        .unwrap()
        .remove("anthropic:a");
    std::fs::write(&foreign, members.to_string()).unwrap();
    assert_eq!(
        resolve(source, b.clone()).unwrap().0.refresh_token,
        "same-refresh"
    );
    assert!(
        !rotations()
            .unwrap()
            .contains_key(&grant_key("same-refresh").unwrap())
    );
    std::fs::write(foreign, original.to_string()).unwrap();
    stored.insert(
        source_key(source, &b).unwrap(),
        rotation("conflicting-successor"),
    );
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    assert!(
        resolve(source, b)
            .err()
            .expect("conflicting rotations must reject")
            .to_string()
            .contains("conflict")
    );
}

#[test]
fn grant_authority_rejects_cycles_without_exposing_credentials() {
    let (_home, source, _, _) = fixture();
    let stored = BTreeMap::from([
        (grant_key("same-refresh").unwrap(), rotation("next-refresh")),
        (grant_key("next-refresh").unwrap(), rotation("same-refresh")),
    ]);
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    let error = resolve(source, credentials("b-access", "same-refresh"))
        .err()
        .expect("cyclic rotation must reject")
        .to_string();
    assert!(error.contains("cycle"));
    assert!(!error.contains("same-refresh"));
}

#[test]
fn grant_authority_is_scoped_to_home_and_claude_provider() {
    let (_home, source, _, _) = fixture();
    let original_home = crate::storage::jcode_dir().unwrap();
    let key = grant_key("same-refresh").unwrap();
    let canonical_home = std::fs::canonicalize(&original_home).unwrap();
    let other_provider = fingerprint(&[
        canonical_home.as_os_str().as_encoded_bytes(),
        b"openai",
        b"same-refresh",
    ]);
    assert_ne!(key, format!("claude-grant:{other_provider}"));
    let (_, ClaudeRefreshSource::External(proof)) =
        resolve(source, credentials("b-access", "same-refresh")).unwrap()
    else {
        panic!("external proof missing")
    };
    let other = tempfile::tempdir().unwrap();
    crate::env::set_var("JCODE_HOME", other.path());
    assert_ne!(key, grant_key("same-refresh").unwrap());
    assert!(proof.reload().is_err());
    crate::env::set_var("JCODE_HOME", original_home);
    assert_eq!(key, grant_key("same-refresh").unwrap());
}

#[test]
fn admission_recovers_the_latest_verified_grant_not_a_spent_legacy_entry() {
    let (_home, source, _, _) = fixture();
    let original = credentials("a-access", "same-refresh");
    let legacy_key = source_key(source, &original).unwrap();
    let stored = BTreeMap::from([(legacy_key.clone(), rotation("first-successor"))]);
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    let (selected, ClaudeRefreshSource::External(proof)) =
        resolve(source, original.clone()).unwrap()
    else {
        panic!("external witness missing")
    };
    assert_eq!(selected.refresh_token, "first-successor");
    proof
        .commit(&selected, &rotation("latest-successor").tokens)
        .unwrap();
    assert_eq!(
        rotations().unwrap()[&legacy_key].tokens.refresh_token,
        "first-successor"
    );
    let label = import_native_credentials_into_account_from(original.clone()).unwrap();
    let (_, ClaudeRefreshSource::External(promoted)) = resolve(source, original).unwrap() else {
        panic!("external witness missing")
    };
    promoted.bind_saved(promoted.saved_pin().unwrap()).unwrap();
    assert_eq!(
        load_credentials_for_account(&label).unwrap().refresh_token,
        "latest-successor"
    );
}

#[test]
fn existing_legacy_binding_follows_its_entry_to_the_latest_verified_successor() {
    let (_home, source, _, _) = fixture();
    let original = credentials("a-access", "same-refresh");
    let legacy_key = source_key(source, &original).unwrap();
    let stored = BTreeMap::from([(legacy_key.clone(), rotation("first-successor"))]);
    crate::storage::write_json_secret(&path().unwrap(), &stored).unwrap();
    let (selected, ClaudeRefreshSource::External(proof)) =
        resolve(source, original.clone()).unwrap()
    else {
        panic!("external witness missing")
    };
    proof
        .commit(&selected, &rotation("latest-successor").tokens)
        .unwrap();
    let label = upsert_account(AnthropicAccount {
        record_id: None,
        label: "legacy-import".into(),
        access: original.access_token.clone(),
        refresh: original.refresh_token.clone(),
        expires: original.expires_at,
        email: None,
        subscription_type: None,
        scopes: vec![],
    })
    .unwrap();
    let (_, ClaudeRefreshSource::External(promoted)) = resolve(source, original).unwrap() else {
        panic!("external witness missing")
    };
    assert_eq!(
        rotations().unwrap()[&legacy_key].tokens.refresh_token,
        "first-successor"
    );
    promoted.bind_saved(promoted.saved_pin().unwrap()).unwrap();
    assert_eq!(
        load_credentials_for_account(&label).unwrap().refresh_token,
        "latest-successor"
    );
}

#[test]
fn failed_token_record_publication_restores_the_original_source_binding_map() {
    let (_home, source, _, _) = fixture();
    let original = credentials("a-access", "same-refresh");
    let (_, ClaudeRefreshSource::External(proof)) = resolve(source, original).unwrap() else {
        panic!("external witness missing")
    };
    let before = rotations().unwrap();
    let account = AnthropicAccount {
        record_id: Some(uuid::Uuid::new_v4().to_string()),
        label: "admission".into(),
        access: "new-access".into(),
        refresh: "new-refresh".into(),
        expires: i64::MAX,
        email: None,
        subscription_type: None,
        scopes: vec![],
    };
    let mut auth = JcodeAuthFile::default();
    auth.anthropic_accounts.push(account.clone());
    let auth_path = crate::storage::jcode_dir().unwrap().join("auth.json");
    std::fs::create_dir(&auth_path).unwrap();
    assert!(
        proof
            .publish_account_admission(&account, &auth, "same-refresh")
            .is_err()
    );
    assert_eq!(
        serde_json::to_value(rotations().unwrap()).unwrap(),
        serde_json::to_value(before).unwrap()
    );
    std::fs::remove_dir(auth_path).unwrap();
    assert_eq!(proof.reload().unwrap().refresh_token, "same-refresh");
}

#[test]
fn conflicting_primary_source_and_grant_records_fail_closed() {
    let (_home, source, foreign, _) = fixture();
    let original = credentials("a-access", "same-refresh");
    let label = import_native_credentials_into_account_from(original.clone()).unwrap();
    let pin = crate::auth::account_pins::claude_pin(&label).unwrap();
    let (_, ClaudeRefreshSource::External(proof)) = resolve(source, original.clone()).unwrap()
    else {
        panic!("external witness missing")
    };
    assert_eq!(proof.saved_pin().unwrap().record_id, pin.record_id);
    let bytes = std::fs::read(&foreign).unwrap();
    let mut broken: serde_json::Value = crate::storage::read_json(&jcode_path().unwrap()).unwrap();
    broken["_claude_source_bindings"][grant_key(&original.refresh_token).unwrap()]["record_id"] =
        serde_json::json!(uuid::Uuid::new_v4().to_string());
    crate::storage::write_json_secret(&jcode_path().unwrap(), &broken).unwrap();
    let error = resolve(source, original).err().unwrap();
    assert!(error.to_string().contains("bindings conflict"));
    assert_eq!(std::fs::read(&foreign).unwrap(), bytes);
}
