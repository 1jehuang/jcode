// Purpose: Exercise imported unpinned account lineage through actual cloud activation.
use super::*;
use std::io::{BufRead, Write};
use std::os::unix::{fs::PermissionsExt, net::UnixListener};

struct SocketOverride(Option<std::ffi::OsString>);
impl Drop for SocketOverride {
    fn drop(&mut self) {
        match &self.0 {
            Some(value) => crate::env::set_var("JCODE_SOCKET", value),
            None => crate::env::remove_var("JCODE_SOCKET"),
        }
    }
}

fn group_rpc(root: &Path) -> (SocketOverride, Vec<std::thread::JoinHandle<Vec<String>>>) {
    let guard = SocketOverride(jcode_env::var_os("JCODE_SOCKET"));
    crate::env::set_var("JCODE_SOCKET", root.join("rpc.sock"));
    let mut threads = Vec::new();
    for (debug, path) in [
        (false, crate::server::socket_path()),
        (true, crate::server::debug_socket_path()),
    ] {
        assert!(path.starts_with(root));
        let listener = UnixListener::bind(path).unwrap();
        listener.set_nonblocking(true).unwrap();
        threads.push(std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            let mut requests = Vec::new();
            while requests.len() < 2 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "private RPC did not finish"
                );
                let (stream, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                        continue;
                    }
                    Err(error) => panic!("private RPC accept: {error}"),
                };
                stream.set_nonblocking(false).unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(1)))
                    .unwrap();
                let mut reader = std::io::BufReader::new(stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 {
                    continue;
                }
                let request: serde_json::Value = serde_json::from_str(&line).unwrap();
                let id = request["id"].as_u64().unwrap();
                let reply = if debug {
                    let command = request["command"].as_str().unwrap();
                    let expected = ["reserve", "import"][requests.len()];
                    assert!(command.starts_with(&format!("group_transfer:{expected}:")));
                    requests.push(expected.into());
                    serde_json::json!({"type":"debug_response","id":id,"ok":true,"output":"{}"})
                } else {
                    assert_eq!(request["type"], "ping");
                    requests.push("ping".into());
                    serde_json::json!({"type":"pong","id":id})
                };
                writeln!(reader.get_mut(), "{reply}").unwrap();
            }
            requests
        }));
    }
    (guard, threads)
}

fn extra_account(family: &str) -> Result<String> {
    let label = if family == "claude" {
        let mut account = claude::list_accounts()?.remove(0);
        account.record_id = None;
        account.label = format!("{family}-extra");
        account.access = "extra-claude-access".into();
        account.refresh = "extra-claude-refresh".into();
        claude::upsert_account(account)?
    } else {
        let mut account = codex::list_accounts()?.remove(0);
        account.record_id = None;
        account.label = format!("{family}-extra");
        account.access_token = "extra-openai-access".into();
        account.refresh_token = "extra-openai-refresh".into();
        codex::upsert_account(account)?
    };
    Ok(rename(family, &label, &format!("{family}-spare"))?.label)
}

fn pin(family: &str, label: &str) -> Result<jcode_provider_core::AccountPin> {
    if family == "claude" {
        account_pins::claude_pin(label)
    } else {
        account_pins::openai_pin(label)
    }
}

fn rename(family: &str, old: &str, new: &str) -> Result<jcode_provider_core::AccountPin> {
    match family {
        "claude" => claude::rename_account(old, new)?,
        _ => codex::rename_account(old, new)?,
    }
    pin(family, new)
}

fn exercise(family: &str, grouped: bool, api: bool) -> Result<()> {
    let sandbox = AuthTestSandbox::new()?;
    let source = sandbox.root().join("source");
    let cloud_home = sandbox.root().join("cloud");
    select_home(&source);
    let (mut local, _) = source_accounts();
    local.working_dir = None;
    local.original_working_dir = None;
    let extra = extra_account(family)?;
    let source_pin = pin(family, &extra)?;
    let provider = family.parse::<TransferProvider>()?;
    let spare = CloudAccount {
        provider,
        label: extra.clone(),
    };
    assert_ne!(local.account_pins[family].record_id, source_pin.record_id);
    let route = if api {
        format!("{family}-api")
    } else {
        format!("{family}-oauth@{}", local.account_pins[family].label)
    };
    local.route_api_method = Some(route.clone());
    local.model = Some(format!("{route}:fixture-model"));
    local.migration_epoch = 1;
    local.save()?;
    let accounts = [
        CloudAccount {
            provider: TransferProvider::Claude,
            label: local.account_pins["claude"].label.clone(),
        },
        CloudAccount {
            provider: TransferProvider::OpenAi,
            label: local.account_pins["openai"].label.clone(),
        },
        spare.clone(),
    ];
    let (payloads, mut captured) = capture_credentials(std::slice::from_ref(&local), &accounts)?;
    let proofs = captured.remove(&local.id).unwrap();
    assert!(proofs.iter().all(|proof| proof.account != spare));
    let baselines = payloads
        .iter()
        .map(|payload| CloudAuthBaseline {
            account: CloudAccount {
                provider: payload.provider(),
                label: payload.label().into(),
            },
            fingerprint: credential_fingerprint(payload),
        })
        .collect::<Vec<_>>();
    storage::write_json_secret(&baseline_path(&local.id)?, &baselines)?;
    let source_defaults = (
        claude::load_auth_file()?.active_anthropic_account,
        codex::load_auth_file()?.active_openai_account,
    );
    storage::write_session_lease(&storage::SessionLease {
        session_id: local.id.clone(),
        epoch: 1,
        away_host: Some("offline-cloud".into()),
        repo_root: None,
        last_sync_snapshot: None,
        last_sync_head: None,
        updated_at: "fixture".into(),
    })?;
    let mut manifest = MoveManifest {
        format_version: FORMAT_VERSION,
        session_id: local.id.clone(),
        epoch: 1,
        source_host: "source-fixture".into(),
        target_host: "offline-cloud".into(),
        created_at: "fixture".into(),
        repo: None,
        env: vec![],
        toolchain_hints: vec![],
        not_transferred: vec![],
        mcp_servers: vec![],
        auth_account: if api {
            None
        } else {
            Some(CloudAccount {
                provider,
                label: local.account_pins[family].label.clone(),
            })
        },
        auth_accounts: accounts.to_vec(),
        auth_pin_proofs: proofs,
    };
    select_home(&cloud_home);
    import(&payloads);
    let imported = pin(family, &extra)?;
    assert_ne!(imported.record_id, source_pin.record_id);
    if grouped {
        let project = sandbox.root().join("project");
        std::fs::create_dir_all(&project)?;
        let project = project.to_string_lossy().into_owned();
        manifest.repo = Some(RepoManifest {
            root: project.clone(),
            working_dir: project.clone(),
            branch: None,
            head: "a".repeat(40),
            snapshot: "b".repeat(40),
            dirty: false,
            origin_url: None,
            git_user_name: None,
            git_user_email: None,
            ignored_files: vec![],
        });
        let directory = inbox_dir()?.join(format!("{}.1", local.id));
        let ids = [local.id.clone(), format!("{}-worker", local.id)];
        let mut members = Vec::new();
        for id in &ids {
            let mut member = local.clone();
            member.id = id.clone();
            member.working_dir = Some(project.clone());
            let mut metadata = manifest.clone();
            metadata.session_id = id.clone();
            let stage = directory.join("members").join(id);
            std::fs::create_dir_all(&stage)?;
            storage::write_json(&stage.join("session.json"), &member)?;
            members.push(serde_json::json!({
                "manifest": metadata, "session_sha256": format!("{:x}", Sha256::digest(std::fs::read(stage.join("session.json"))?)),
                "todos_sha256": null,
            }));
        }
        storage::write_json(
            &directory.join("group.json"),
            &serde_json::json!({
                "version":1, "preview":false, "excluded_session_ids":[], "coordinator":local.id, "members":members,
                "swarm":{"version":1,"transfer_id":"unpinned-fixture","destination_host":"offline-cloud","swarms":[],
                    "sessions":ids.iter().map(|id| serde_json::json!({"session_id":id,"epoch":1,"previous_lease":null})).collect::<Vec<_>>()},
            }),
        )?;
        let (_socket, threads) = group_rpc(sandbox.root());
        let activated = run_activate(&local.id, 1);
        for thread in threads {
            assert_eq!(thread.join().unwrap().len(), 2);
        }
        activated?;
        for id in &ids {
            let member = session::Session::load(id)?;
            assert_ne!(member.account_pins[family].record_id, imported.record_id);
            assert!(storage::read_session_lease(id).unwrap().is_here());
        }
    } else {
        stage(&local, &manifest);
        run_activate(&local.id, 1)?;
    }
    let records: Vec<serde_json::Value> = read_json(&transferred_accounts_path(&local.id)?)?;
    let recorded_extra = records
        .iter()
        .find(|record| record["provider"] == family && record["label"] == extra)
        .and_then(|record| record["record_id"].as_str())
        .map(str::to_owned);
    let mut cloud = session::Session::load(&local.id)?;
    assert_ne!(cloud.account_pins[family].record_id, imported.record_id);
    let defaults = (
        claude::load_auth_file()?.active_anthropic_account,
        codex::load_auth_file()?.active_openai_account,
    );
    cloud.account_pins.insert(family.into(), imported.clone());
    if family == "claude" {
        claude::update_account_tokens(
            &extra,
            "remote-extra-access",
            "remote-extra-refresh",
            i64::MAX,
        )?;
    } else {
        codex::update_account_tokens(
            &extra,
            "remote-extra-access",
            "remote-extra-refresh",
            None,
            None,
            Some(i64::MAX),
        )?;
    }
    let renamed = rename(family, &extra, &format!("renamed-{family}-spare"))?;
    assert_eq!(renamed.record_id, imported.record_id);
    cloud.account_pins.insert(family.into(), renamed.clone());
    let route = if api {
        format!("{family}-api")
    } else {
        format!("{family}-oauth@{}", renamed.label)
    };
    cloud.route_api_method = Some(route.clone());
    cloud.model = Some(format!("{route}:fixture-model"));
    cloud.save_prepared()?;
    assert_eq!(
        (
            claude::load_auth_file()?.active_anthropic_account,
            codex::load_auth_file()?.active_openai_account
        ),
        defaults
    );
    if grouped {
        assert!(
            export_return_archive(&cloud.id, 2, true)
                .unwrap_err()
                .to_string()
                .contains("group return is not implemented")
        );
        assert!(
            run_return(Some(&cloud.id), &Target::default(), false, false)
                .unwrap_err()
                .to_string()
                .contains("group return is not implemented")
        );
        let mut exported = cloud.clone();
        let (_, proofs) = return_pin_proofs(&mut exported)?;
        anyhow::ensure!(
            proofs.iter().any(|proof| proof.account == spare),
            "un-pinned imported group record lost its departure label"
        );
        assert_eq!(recorded_extra, imported.record_id);
        assert_eq!(records.len(), accounts.len());
        assert_eq!(exported.account_pins[family].label, extra);
        assert_eq!(exported.account_pins[family].record_id, imported.record_id);
        run_credentials(
            family,
            &extra,
            true,
            Some(&serde_json::to_string(&exported.account_pins[family])?),
        )?;
        assert_eq!(
            session::Session::load(&cloud.id)?.account_pins,
            cloud.account_pins
        );
        return Ok(());
    }
    let mut script = String::from(
        "#!/bin/sh\nset -eu\ncase \"$1\" in\n*\"'--help'\"*) printf '%s\\n' '--expected-pin';;\n*\"'cancel-return'\"*) printf 'cancel\\n' >> \"$JCODE_HOME/return-calls\";;\n*\"'complete-return'\"*) printf 'complete\\n' >> \"$JCODE_HOME/return-calls\";;\n*\"'export'\"*) cat \"$JCODE_HOME/return-fixture.tar\";;\n*\"'credentials'\"*) printf 'credentials\\n' >> \"$JCODE_HOME/return-calls\"\n",
    );
    for (index, account) in accounts.iter().enumerate() {
        let expected = (account == &spare)
            .then(|| serde_json::to_string(&renamed))
            .transpose()?;
        run_credentials(
            account.provider.as_str(),
            &account.label,
            true,
            expected.as_deref(),
        )?;
        let payload = if account == &spare {
            account_pins::export_cloud_pin(provider, &renamed)?.with_label(&extra)?
        } else {
            transfer::export_cloud_account_at(
                &storage::jcode_dir()?,
                account.provider,
                Some(&account.label),
            )?
        };
        std::fs::write(source.join(format!("payload-{index}")), payload.as_bytes())?;
        let guard = if account == &spare {
            format!(
                "case \"$1\" in *\"'--expected-pin'\"*\"{}\"*) ;; *) exit 97;; esac; ",
                imported.record_id.as_ref().unwrap()
            )
        } else {
            String::new()
        };
        script.push_str(&format!("case \"$1\" in *\"'--provider' '{}'\"*) case \"$1\" in *\"'--account' '{}'\"*) {guard}cat \"$JCODE_HOME/payload-{index}\"; exit 0;; esac;; esac\n", account.provider.as_str(), account.label));
    }
    script.push_str("exit 91;;\n*) exit 92;;\nesac\n");
    let transport = source.join("unpinned-transport.sh");
    std::fs::write(&transport, script)?;
    std::fs::set_permissions(&transport, std::fs::Permissions::from_mode(0o700))?;
    let archive = export_return_archive(&cloud.id, 2, true)?;
    assert_eq!(
        session::Session::load(&cloud.id)?.account_pins,
        cloud.account_pins
    );
    std::fs::write(source.join("return-fixture.tar"), archive)?;
    select_home(&source);
    let target = Target {
        transport: Some(transport.to_string_lossy().into_owned()),
        ..Target::default()
    };
    run_return(Some(&local.id), &target, false, false)?;
    assert_eq!(recorded_extra, imported.record_id);
    assert_eq!(records.len(), accounts.len());
    let returned = session::Session::load(&local.id)?;
    assert_eq!(returned.account_pins[family].label, extra);
    assert_eq!(
        returned.account_pins[family].record_id,
        source_pin.record_id
    );
    assert_eq!(
        (
            claude::load_auth_file()?.active_anthropic_account,
            codex::load_auth_file()?.active_openai_account
        ),
        source_defaults
    );
    assert!(storage::read_session_lease(&local.id).unwrap().is_here());
    let route = if api {
        format!("{family}-api")
    } else {
        format!("{family}-oauth@{extra}")
    };
    assert_eq!(returned.route_api_method.as_deref(), Some(route.as_str()));
    assert_eq!(
        returned.model.as_deref(),
        Some(format!("{route}:fixture-model").as_str())
    );
    Ok(())
}

#[test]
fn missing_explicit_unpinned_account_preserves_records() {
    for (family, provider) in [
        ("claude", TransferProvider::Claude),
        ("openai", TransferProvider::OpenAi),
    ] {
        let _sandbox = AuthTestSandbox::new().unwrap();
        let (sess, _) = source_accounts();
        let saved = CloudAccount {
            provider,
            label: sess.account_pins[family].label.clone(),
        };
        record_transferred_accounts(&sess, std::slice::from_ref(&saved)).unwrap();
        let path = transferred_accounts_path(&sess.id).unwrap();
        let before = std::fs::read(&path).unwrap();
        let missing = CloudAccount {
            provider,
            label: "missing-transferred-account".into(),
        };
        assert!(record_transferred_accounts(&sess, &[saved, missing]).is_err());
        assert_eq!(std::fs::read(path).unwrap(), before);
    }
}

#[test]
fn matching_departed_pin_is_retained_before_lookup() {
    for (family, provider) in [
        ("claude", TransferProvider::Claude),
        ("openai", TransferProvider::OpenAi),
    ] {
        let _sandbox = AuthTestSandbox::new().unwrap();
        let (sess, _) = source_accounts();
        let original = &sess.account_pins[family];
        match provider {
            TransferProvider::Claude => {
                claude::remove_account(&original.label).unwrap();
            }
            TransferProvider::OpenAi => {
                codex::remove_account(&original.label).unwrap();
            }
        }
        let account = CloudAccount {
            provider,
            label: original.label.clone(),
        };
        record_transferred_accounts(&sess, &[account]).unwrap();
        let records: Vec<serde_json::Value> =
            read_json(&transferred_accounts_path(&sess.id).unwrap()).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0]["record_id"].as_str(),
            original.record_id.as_deref()
        );
    }
}

#[test]
fn single_claude() {
    let results = [false, true].map(|api| exercise("claude", false, api));
    assert!(results.iter().all(Result::is_ok), "{results:?}");
}
#[test]
fn single_openai() {
    let results = [false, true].map(|api| exercise("openai", false, api));
    assert!(results.iter().all(Result::is_ok), "{results:?}");
}
#[test]
fn group_claude() {
    let results = [false, true].map(|api| exercise("claude", true, api));
    assert!(results.iter().all(Result::is_ok), "{results:?}");
}
#[test]
fn group_openai() {
    let results = [false, true].map(|api| exercise("openai", true, api));
    assert!(results.iter().all(Result::is_ok), "{results:?}");
}
