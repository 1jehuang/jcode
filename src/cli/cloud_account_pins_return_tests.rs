#[cfg(unix)]
#[test]
fn cloud_return_tracks_renamed_accounts_by_departure_record_identity() {
    let sandbox = AuthTestSandbox::new().unwrap();
    for (family, provider) in [
        ("claude", TransferProvider::Claude),
        ("openai", TransferProvider::OpenAi),
    ] {
        for api in [false, true] {
            let root = sandbox.root().join(format!("{family}-{api}"));
            let (local, target, source) = return_fixture(&root, false);
            let stage = root.join("return-stage");
            let mut cloud: session::Session = read_json(&stage.join("session.json")).unwrap();
            let transferred = cloud.account_pins.iter().map(|(family, pin)| {
            serde_json::json!({"provider":family,"label":pin.label,"record_id":pin.record_id})
        }).collect::<Vec<_>>();
            let original = local.account_pins[family].label.clone();
            let remote_id = cloud.account_pins[family].record_id.clone().unwrap();
            select_home(&root.join("cloud"));
            let renamed = format!("renamed-{family}");
            match provider {
                TransferProvider::Claude => {
                    let mut auth = claude::load_auth_file().unwrap();
                    auth.anthropic_accounts
                        .iter_mut()
                        .find(|a| a.label == original)
                        .unwrap()
                        .label = renamed.clone();
                    claude::save_auth_file(&auth).unwrap();
                }
                TransferProvider::OpenAi => {
                    let mut auth = codex::load_auth_file().unwrap();
                    auth.openai_accounts
                        .iter_mut()
                        .find(|a| a.label == original)
                        .unwrap()
                        .label = renamed.clone();
                    codex::save_auth_file(&auth).unwrap();
                }
            };
            let pin = match provider {
                TransferProvider::Claude => account_pins::claude_pin(&renamed).unwrap(),
                TransferProvider::OpenAi => account_pins::openai_pin(&renamed).unwrap(),
            };
            assert_eq!(pin.record_id.as_deref(), Some(remote_id.as_str()));
            cloud.account_pins.insert(family.into(), pin.clone());
            cloud.route_api_method = Some(if api {
                format!("{family}-api")
            } else {
                format!("{family}-oauth@{renamed}")
            });
            cloud.model = Some(if api {
                format!("{family}-api:fixture-model")
            } else {
                format!("{family}-oauth@{renamed}:fixture-model")
            });
            let payload = account_pins::export_cloud_pin(provider, &pin).unwrap();
            // The authenticated remote binds the export back to the source label.
            let wire = String::from_utf8(payload.as_bytes().to_vec()).unwrap();
            let old_json = serde_json::to_string(&renamed).unwrap();
            assert_eq!(wire.matches(&old_json).count(), 2);
            let wire = wire.replace(&old_json, &serde_json::to_string(&original).unwrap());
            std::fs::write(source.join(format!("{family}.payload")), &wire).unwrap();
            let replacement = wire
                .replace("cloud-rotated", "unrelated-access")
                .replace("cloud-refresh", "unrelated-refresh");
            transfer::import_cloud_handoff_at(
                &storage::jcode_dir().unwrap(),
                provider,
                &original,
                replacement.as_bytes(),
            )
            .unwrap();
            cloud.migration_epoch = 1;
            cloud.save_prepared().unwrap();
            storage::write_session_lease(&storage::SessionLease {
                session_id: cloud.id.clone(),
                epoch: 1,
                away_host: None,
                repo_root: None,
                last_sync_snapshot: None,
                last_sync_head: None,
                updated_at: "fixture".into(),
            })
            .unwrap();
            storage::write_json_secret(
                &transferred_accounts_path(&cloud.id).unwrap(),
                &transferred,
            )
            .unwrap();
            let archive = export_return_archive(&cloud.id, 2, true).unwrap();
            std::fs::write(source.join("return-fixture.tar"), archive).unwrap();
            let script = source.join("return-transport.sh");
            let current = std::fs::read_to_string(&script).unwrap();
            let old = format!("*\"'--provider' '{family}'\"*) cat");
            let new = format!(
                "*\"'--provider' '{family}'\"*) case \"$1\" in *\"'--expected-pin'\"*\"{remote_id}\"*) ;; *) exit 97 ;; esac; cat"
            );
            assert!(current.contains(&old));
            std::fs::write(&script, current.replace(&old, &new)).unwrap();
            select_home(&source);
            run_return(Some(&local.id), &target, false, false)
                .expect("renaming the same remote account must preserve a verified return");
            let returned = session::Session::load(&local.id).unwrap();
            assert_eq!(
                returned.account_pins[family].record_id,
                local.account_pins[family].record_id
            );
            assert_eq!(returned.account_pins[family].label, original);
            assert_eq!(
                returned.route_api_method.as_deref(),
                Some(
                    if api {
                        format!("{family}-api")
                    } else {
                        format!("{family}-oauth@{original}")
                    }
                    .as_str()
                )
            );
            assert_eq!(
                returned.model.as_deref(),
                Some(
                    if api {
                        format!("{family}-api:fixture-model")
                    } else {
                        format!("{family}-oauth@{original}:fixture-model")
                    }
                    .as_str()
                )
            );
            let access = match provider {
                TransferProvider::Claude => {
                    account_pins::load_claude(&returned.account_pins[family])
                        .unwrap()
                        .0
                        .access_token
                }
                TransferProvider::OpenAi => {
                    account_pins::load_openai(&returned.account_pins[family])
                        .unwrap()
                        .0
                        .access_token
                }
            };
            assert_eq!(access, "cloud-rotated");
            assert!(storage::read_session_lease(&local.id).unwrap().is_here());
        }
    }
}

#[cfg(unix)]
#[test]
fn cloud_return_rejects_ambiguous_transferred_record_identity() {
    let sandbox = AuthTestSandbox::new().unwrap();
    let (_, _, _) = return_fixture(sandbox.root(), false);
    let mut cloud: session::Session =
        read_json(&sandbox.root().join("return-stage/session.json")).unwrap();
    select_home(&sandbox.root().join("cloud"));
    let account = CloudAccount {
        provider: TransferProvider::Claude,
        label: cloud.account_pins["claude"].label.clone(),
    };
    record_transferred_accounts(&cloud, &[account]).unwrap();
    let path = transferred_accounts_path(&cloud.id).unwrap();
    let mut records: Vec<serde_json::Value> = read_json(&path).unwrap();
    records.push(records[0].clone());
    storage::write_json_secret(&path, &records).unwrap();
    assert!(return_pin_proofs(&mut cloud).is_err());
    records[0]["record_id"] = "removed-record-a".into();
    records[1]["record_id"] = "removed-record-b".into();
    storage::write_json_secret(&path, &records).unwrap();
    assert!(return_pin_proofs(&mut cloud).is_err());
    claude::remove_account(&cloud.account_pins["claude"].label).unwrap();
    assert!(return_pin_proofs(&mut cloud).is_err());
}

#[cfg(unix)]
#[test]
fn transcript_proofs_preserve_store_errors_and_legacy_pin_validation() {
    let sandbox = AuthTestSandbox::new().unwrap();
    for (family, store) in [("claude", "auth.json"), ("openai", "openai-auth.json")] {
        let root = sandbox.root().join(family);
        let (_, _, _) = return_fixture(&root, false);
        let mut cloud: session::Session =
            read_json(&root.join("return-stage/session.json")).unwrap();
        select_home(&root.join("cloud"));
        cloud.route_api_method = Some(format!("{family}-oauth@{}", cloud.account_pins[family].label));
        let original = cloud.account_pins.clone();
        let path = storage::jcode_dir().unwrap().join(store);
        let bytes = std::fs::read(&path).unwrap();
        let backup = path.with_extension("bak");
        let backup_bytes = std::fs::read(&backup).unwrap();
        std::fs::write(&path, "{").unwrap();
        std::fs::write(&backup, "{").unwrap();
        assert!(return_pin_proofs(&mut cloud).is_err());
        assert_eq!(cloud.account_pins, original);
        std::fs::write(&path, bytes).unwrap();
        std::fs::write(&backup, backup_bytes).unwrap();
        let pin = cloud.account_pins.get_mut(family).unwrap();
        pin.record_id = None;
        pin.identity = Some("missing-legacy-identity".into());
        assert!(return_pin_proofs(&mut cloud).is_err());
        if family == "openai" {
            cloud.account_pins = original;
            cloud.account_pins.get_mut(family).unwrap().identity = Some("id:other-workspace".into());
            assert!(return_pin_proofs(&mut cloud).is_err());
        }
    }
}

#[cfg(unix)]
#[test]
fn missing_grant_keeps_provider_scoped_departure_metadata_after_rename() {
    let sandbox = AuthTestSandbox::new().unwrap();
    for (family, provider) in [("claude", TransferProvider::Claude), ("openai", TransferProvider::OpenAi)] {
        let root = sandbox.root().join(family);
        let (_, _, _) = return_fixture(&root, false);
        let mut cloud: session::Session = read_json(&root.join("return-stage/session.json")).unwrap();
        select_home(&root.join("cloud"));
        let accounts = cloud.account_pins.iter().map(|(family, pin)| CloudAccount {
            provider: family.parse().unwrap(), label: pin.label.clone(),
        }).collect::<Vec<_>>();
        record_transferred_accounts(&cloud, &accounts).unwrap();
        let old = cloud.account_pins[family].clone();
        let renamed = format!("renamed-{family}");
        match provider {
            TransferProvider::Claude => {
                claude::rename_account(&old.label, &renamed).unwrap();
                claude::remove_account(&renamed).unwrap();
            }
            TransferProvider::OpenAi => {
                codex::rename_account(&old.label, &renamed).unwrap();
                codex::remove_account(&renamed).unwrap();
            }
        }
        cloud.account_pins.get_mut(family).unwrap().label = renamed.clone();
        cloud.route_api_method = Some(format!("{family}-oauth@{renamed}"));
        cloud.model = Some(format!("{family}-oauth@{renamed}:fixture-model"));
        let path = transferred_accounts_path(&cloud.id).unwrap();
        let mut records: Vec<serde_json::Value> = read_json(&path).unwrap();
        records.push(serde_json::json!({"provider": if family == "claude" { "openai" } else { "claude" },
            "label": "foreign-lineage", "record_id": old.record_id}));
        storage::write_json_secret(&path, &records).unwrap();
        let retained = cloud.account_pins.clone();
        let (_, proofs) = return_pin_proofs(&mut cloud).unwrap();
        assert_eq!(cloud.account_pins[family], old);
        for (other, pin) in retained.iter().filter(|(other, _)| other.as_str() != family) {
            assert_eq!(&cloud.account_pins[other], pin);
        }
        assert!(!proofs.iter().any(|proof| proof.account.provider == provider));
        assert_eq!(cloud.route_api_method, Some(format!("{family}-oauth@{}", old.label)));
        assert_eq!(cloud.model, Some(format!("{family}-oauth@{}:fixture-model", old.label)));
    }
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum CloudGrantChange {
    Removed,
    Replaced,
    Reselected,
}

#[cfg(unix)]
fn return_after_cloud_account_change(keep_local: bool, change: CloudGrantChange) {
    let sandbox = AuthTestSandbox::new().unwrap();
    for (family, provider, auth_name) in [
        ("claude", TransferProvider::Claude, "auth.json"),
        ("openai", TransferProvider::OpenAi, "openai-auth.json"),
    ] {
        for api in [false, true] {
            let root = sandbox.root().join(format!("{family}-{api}"));
            let (mut local, target, source) = return_fixture(&root, false);
            if api {
                local.route_api_method = Some(format!("{family}-api"));
                storage::write_json(&session::session_path(&local.id).unwrap(), &local).unwrap();
            }
            let mut cloud: session::Session =
                read_json(&root.join("return-stage/session.json")).unwrap();
            select_home(&root.join("cloud"));
            let accounts = cloud
                .account_pins
                .iter()
                .map(|(family, pin)| CloudAccount {
                    provider: family.parse().unwrap(),
                    label: pin.label.clone(),
                })
                .collect::<Vec<_>>();
            record_transferred_accounts(&cloud, &accounts).unwrap();
            let old = cloud.account_pins[family].clone();
            let captured = old.record_id.clone().unwrap();
            match provider {
                TransferProvider::Claude if matches!(change, CloudGrantChange::Removed) => {
                    claude::remove_account(&old.label).unwrap();
                }
                TransferProvider::OpenAi if matches!(change, CloudGrantChange::Removed) => {
                    codex::remove_account(&old.label).unwrap();
                }
                TransferProvider::Claude => {
                    let mut replacement = claude::load_auth_file()
                        .unwrap()
                        .anthropic_accounts
                        .into_iter()
                        .find(|a| a.label == old.label)
                        .unwrap();
                    replacement.record_id = None;
                    replacement.email = None;
                    replacement.access = "replacement-access".into();
                    replacement.refresh = "replacement-refresh".into();
                    claude::upsert_account(replacement).unwrap();
                }
                TransferProvider::OpenAi => {
                    let mut replacement = codex::load_auth_file()
                        .unwrap()
                        .openai_accounts
                        .into_iter()
                        .find(|a| a.label == old.label)
                        .unwrap();
                    replacement.record_id = None;
                    replacement.email = None;
                    replacement.account_id = None;
                    replacement.id_token = None;
                    replacement.access_token = "replacement-access".into();
                    replacement.refresh_token = "replacement-refresh".into();
                    codex::upsert_account(replacement).unwrap();
                }
            }
            if matches!(change, CloudGrantChange::Reselected) {
                let selected = match provider {
                    TransferProvider::Claude => account_pins::claude_pin(&old.label).unwrap(),
                    TransferProvider::OpenAi => account_pins::openai_pin(&old.label).unwrap(),
                };
                assert_ne!(selected.record_id, old.record_id);
                cloud.account_pins.insert(family.into(), selected);
            } else {
                assert_eq!(cloud.account_pins[family], old);
            }
            assert!(account_pins::export_cloud_pin(provider, &old).is_err());
            cloud.route_api_method = Some(format!("{family}-oauth@{}", old.label));
            cloud.model = Some(format!("{family}-oauth@{}:fixture-model", old.label));
            cloud.migration_epoch = 1;
            cloud.save_prepared().unwrap();
            storage::write_session_lease(&storage::SessionLease {
                session_id: cloud.id.clone(),
                epoch: 1,
                away_host: None,
                repo_root: None,
                last_sync_snapshot: None,
                last_sync_head: None,
                updated_at: "fixture".into(),
            })
            .unwrap();
            let archive = export_return_archive(&cloud.id, 2, true)
                .expect("a transcript archive must not require the departed cloud login");
            assert_eq!(export_return_archive(&cloud.id, 2, true).unwrap(), archive);
            assert_eq!(
                session::Session::load(&cloud.id).unwrap().account_pins,
                cloud.account_pins
            );
            std::fs::write(source.join("return-fixture.tar"), archive).unwrap();
            let script = source.join("return-transport.sh");
            let current = std::fs::read_to_string(&script).unwrap();
            let marker = "printf 'credentials\\n' >> \"$JCODE_HOME/return-calls\"";
            assert!(current.contains(marker));
            let guarded = format!(
                "case \"$1\" in *\"'--provider' '{family}'\"*\"'--expected-pin'\"*\"{captured}\"*) exit 23 ;; esac\n{marker}"
            );
            std::fs::write(&script, current.replace(marker, &guarded)).unwrap();
            select_home(&source);
            let before = std::fs::read(source.join(auth_name)).unwrap();
            let result = run_return(Some(&local.id), &target, false, keep_local);
            assert_eq!(std::fs::read(source.join(auth_name)).unwrap(), before);
            let restored = session::Session::load(&local.id).unwrap();
            assert_eq!(restored.account_pins, local.account_pins);
            if keep_local {
                result.expect(
                    "keeping local auth must return the transcript after cloud account replacement",
                );
                assert_eq!(restored.route_api_method, local.route_api_method);
                assert_eq!(restored.model, local.model);
                assert_eq!(restored.title.as_deref(), Some("returned cloud transcript"));
                assert_eq!(
                    std::fs::read_to_string(source.join("return-calls")).unwrap(),
                    "complete\n"
                );
                assert!(storage::read_session_lease(&local.id).unwrap().is_here());
            } else {
                assert!(
                    result.is_err(),
                    "normal return must retain the departed-record export guard"
                );
                assert_eq!(restored.title, local.title);
                assert_eq!(
                    storage::read_session_lease(&local.id).unwrap().away_host.as_deref(),
                    Some("offline-cloud")
                );
                assert!(
                    std::fs::read_to_string(source.join("return-calls"))
                        .unwrap()
                        .lines()
                        .any(|line| line == "cancel")
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn keep_local_auth_returns_transcript_after_cloud_account_replacement() {
    return_after_cloud_account_change(true, CloudGrantChange::Reselected);
}

#[cfg(unix)]
#[test]
fn normal_auth_return_rejects_replaced_cloud_account_without_importing_it() {
    return_after_cloud_account_change(false, CloudGrantChange::Reselected);
}

#[cfg(unix)]
#[test]
fn retained_removed_cloud_pin_allows_keep_local_auth_return() {
    return_after_cloud_account_change(true, CloudGrantChange::Removed);
}

#[cfg(unix)]
#[test]
fn retained_replaced_cloud_pin_allows_keep_local_auth_return() {
    return_after_cloud_account_change(true, CloudGrantChange::Replaced);
}

#[cfg(unix)]
#[test]
fn retained_removed_cloud_pin_keeps_normal_credential_return_strict() {
    return_after_cloud_account_change(false, CloudGrantChange::Removed);
}

#[cfg(unix)]
#[test]
fn retained_replaced_cloud_pin_keeps_normal_credential_return_strict() {
    return_after_cloud_account_change(false, CloudGrantChange::Replaced);
}
