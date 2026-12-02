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
            cloud.save().unwrap();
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
}
