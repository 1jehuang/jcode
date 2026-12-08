use super::*;
use crate::auth::claude_cli_completion::{self, LoginSource};
use crate::config::Config;
use std::io::{BufRead, Read, Write};
use std::process::{Command, Stdio};

const CHILD: &str = "JCODE_TEST_CLAUDE_ADMISSION_CHILD";
const READY: &str = "TEST_SOURCE_AUTHORITY_PUBLISHED";

fn child(mode: &str) -> Command {
    let mut command = jcode_env::command(std::env::current_exe().unwrap());
    let module = module_path!().strip_prefix("jcode_base::").unwrap();
    command
        .args([
            "--exact",
            &format!("{module}::publication_child"),
            "--nocapture",
        ])
        .env(CHILD, mode)
        .env("JCODE_TEST_SESSION", "1");
    command
}

fn wait_after_publication(phase: source_store::Phase) -> Result<()> {
    if phase == source_store::Phase::SourcePublished {
        println!("{READY}");
        std::io::stdout().flush()?;
        let mut byte = [0];
        std::io::stdin().read_exact(&mut byte)?;
        anyhow::bail!("publication checkpoint unexpectedly resumed");
    }
    Ok(())
}

fn successor(access: &str, refresh: &str) -> crate::auth::oauth::OAuthTokens {
    crate::auth::oauth::OAuthTokens {
        access_token: access.into(),
        refresh_token: refresh.into(),
        expires_at: i64::MAX,
        id_token: None,
        scopes: vec!["user:inference".into()],
    }
}

#[test]
fn publication_child() {
    let Ok(mode) = jcode_env::var(CHILD) else {
        return;
    };
    let path = super::super::claude_code_path().unwrap();
    let original = super::super::load_claude_code_credentials().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    if mode == "read-retired" {
        assert!(super::super::load_credentials_with_source().is_err());
        let before = std::fs::read(super::super::jcode_path().unwrap()).unwrap();
        assert!(super::super::import_native_credentials_into_account_from(original).is_err());
        assert_eq!(
            std::fs::read(super::super::jcode_path().unwrap()).unwrap(),
            before
        );
        return;
    }
    if mode.starts_with("read-") {
        let (current, ClaudeRefreshSource::External(proof)) =
            super::super::load_credentials_with_source().unwrap()
        else {
            panic!("a fresh reader discarded the original external source")
        };
        let expected = if mode == "read-validation" {
            "restart-rotated"
        } else {
            "restart-original"
        };
        assert_eq!(current.access_token, expected);
        let id = proof.saved_pin().unwrap().record_id.clone();
        let label =
            super::super::import_native_credentials_into_account_from(original.clone()).unwrap();
        assert_eq!(
            crate::auth::account_pins::claude_pin(&label)
                .unwrap()
                .record_id,
            id
        );
        assert_eq!(super::super::list_accounts().unwrap().len(), 1);
        if mode == "read-validation" {
            assert_eq!(
                std::fs::read(crate::storage::jcode_dir().unwrap().join("provider-count")).unwrap(),
                b"1"
            );
            let acquired =
                claude_cli_completion::capture(&current, LoginSource::File(path.clone()), None)
                    .unwrap();
            let validated = runtime
                .block_on(
                    claude_cli_completion::with_validation_refreshes_from_source(
                        current.clone(),
                        LoginSource::File(path.clone()),
                        async {
                            crate::auth::oauth::refresh_claude_tokens_with_request(
                                &current.refresh_token,
                                |grant| async move {
                                    assert_eq!(grant, "restart-r1");
                                    Ok(successor("restart-second", "restart-r2"))
                                },
                            )
                            .await?;
                            Ok(())
                        },
                    ),
                )
                .unwrap();
            let completed = claude_cli_completion::capture(
                &validated,
                LoginSource::File(path),
                Some(&acquired),
            )
            .unwrap();
            assert_eq!(completed.saved_account.as_deref(), Some(label.as_str()));
            assert_eq!(
                claude_cli_completion::fingerprint(&super::super::load_credentials().unwrap()),
                completed.fingerprint
            );
            assert_eq!(
                crate::auth::account_pins::claude_pin(&label)
                    .unwrap()
                    .record_id,
                id
            );
            assert_eq!(super::super::list_accounts().unwrap().len(), 1);
        }
        return;
    }
    let _hook = source_store::TestHook::set(wait_after_publication);
    if mode == "ordinary" {
        super::super::import_native_credentials_into_account_from(original).unwrap();
    } else {
        assert_eq!(mode, "validation");
        runtime
            .block_on(
                claude_cli_completion::with_validation_refreshes_from_source(
                    original.clone(),
                    LoginSource::File(path),
                    async {
                        crate::auth::oauth::refresh_claude_tokens_with_request(
                            &original.refresh_token,
                            |grant| async move {
                                assert_eq!(grant, "restart-r0");
                                std::fs::write(
                                    crate::storage::jcode_dir().unwrap().join("provider-count"),
                                    b"1",
                                )?;
                                Ok(successor("restart-rotated", "restart-r1"))
                            },
                        )
                        .await?;
                        Ok(())
                    },
                ),
            )
            .unwrap();
    }
    panic!("admission did not reach its publication checkpoint");
}

fn interrupted(mode: &str) {
    let sandbox = crate::auth::test_sandbox::AuthTestSandbox::new().unwrap();
    let config = sandbox.root().join("claude");
    let previous: Vec<_> = [
        "CLAUDE_CONFIG_DIR",
        "CLAUDE_CODE_OAUTH_TOKEN",
        "JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES",
    ]
    .into_iter()
    .map(|key| (key, jcode_env::var_os(key)))
    .collect();
    crate::env::set_var("CLAUDE_CONFIG_DIR", &config);
    crate::env::remove_var("CLAUDE_CODE_OAUTH_TOKEN");
    crate::env::remove_var("JCODE_TRUSTED_EXTERNAL_AUTH_SOURCES");
    struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (key, value) in self.0.drain(..) {
                match value {
                    Some(value) => crate::env::set_var(key, value),
                    None => crate::env::remove_var(key),
                }
            }
        }
    }
    let _restore = Restore(previous);
    std::fs::create_dir_all(&config).unwrap();
    let file = config.join(".credentials.json");
    let foreign = serde_json::json!({"claudeAiOauth": {
        "accessToken":"restart-original", "refreshToken":"restart-r0", "expiresAt":i64::MAX,
        "scopes":["user:inference"]
    }})
    .to_string();
    std::fs::write(&file, &foreign).unwrap();
    Config::allow_external_auth_source_for_path(super::super::CLAUDE_CODE_AUTH_SOURCE_ID, &file)
        .unwrap();
    super::super::save_auth_file(&JcodeAuthFile::default()).unwrap();
    let mut process = child(mode)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = std::io::BufReader::new(process.stdout.take().unwrap());
    let mut line = String::new();
    loop {
        assert!(
            output.read_line(&mut line).unwrap() > 0,
            "child exited before durable publication: {line}"
        );
        if line.contains(READY) {
            break;
        }
    }
    process.kill().unwrap();
    assert!(!process.wait().unwrap().success());
    let value: serde_json::Value =
        crate::storage::read_json(&super::super::jcode_path().unwrap()).unwrap();
    if !source_store::bindings(&value).unwrap().is_empty() {
        let secondary = sandbox.root().join(FILE);
        if secondary.is_file() {
            std::fs::remove_file(&secondary).unwrap();
        }
        std::fs::create_dir(&secondary).unwrap();
    }
    let fresh = child(&format!("read-{mode}")).output().unwrap();
    assert!(
        fresh.status.success(),
        "fresh reader/retry failed:\n{}\n{}",
        String::from_utf8_lossy(&fresh.stdout),
        String::from_utf8_lossy(&fresh.stderr)
    );
    let mut previous = super::super::list_accounts().unwrap().remove(0);
    let retired_id = previous.record_id.clone();
    super::super::remove_account(&previous.label).unwrap();
    let fresh = child("read-retired").output().unwrap();
    assert!(
        fresh.status.success(),
        "removed source revived: {}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    previous.record_id = None;
    let replacement = super::super::upsert_account(previous).unwrap();
    assert_ne!(
        crate::auth::account_pins::claude_pin(&replacement)
            .unwrap()
            .record_id,
        retired_id
    );
    let fresh = child("read-retired").output().unwrap();
    assert!(
        fresh.status.success(),
        "replacement source revived: {}",
        String::from_utf8_lossy(&fresh.stderr)
    );
    assert_eq!(std::fs::read_to_string(file).unwrap(), foreign);
}

#[test]
fn interrupted_ordinary_import_has_one_durable_source_and_record() {
    interrupted("ordinary");
}

#[test]
fn interrupted_validation_has_one_durable_source_and_record() {
    interrupted("validation");
}
