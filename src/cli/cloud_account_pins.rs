use super::*;
use crate::auth::account_pins;

/// Never infer OAuth from a bare provider name: it may actually use an API key.
pub(super) fn oauth_selection(
    sess: &session::Session,
) -> Result<Option<(TransferProvider, Option<&str>)>> {
    let route = sess.route_api_method.as_deref().or_else(|| {
        sess.model
            .as_deref()
            .and_then(|model| model.split_once(':').map(|(route, _)| route))
    });
    let Some(route) = route else { return Ok(None) };
    let method = route.split('@').next().unwrap_or(route);
    let provider = match method {
        "openai-oauth" => TransferProvider::OpenAi,
        "claude-oauth" => TransferProvider::Claude,
        _ => return Ok(None),
    };
    let label = crate::provider::oauth_account_label(route);
    if route.contains('@') && label.is_none() {
        bail!("session has an invalid saved OAuth account route");
    }
    Ok(Some((provider, label)))
}

pub(super) fn session_credentials(
    sess: &session::Session,
) -> Result<Option<CloudCredentialTransfer>> {
    let Some((provider, label)) = oauth_selection(sess)? else {
        return Ok(None);
    };
    let pin = sess.account_pins.get(match provider {
        TransferProvider::Claude => "claude",
        TransferProvider::OpenAi => "openai",
    });
    if let Some(pin) = pin {
        return Ok(Some(account_pins::export_cloud_pin(provider, pin)?));
    }
    Ok(Some(transfer::export_cloud_account_at(
        &storage::jcode_dir()?,
        provider,
        label,
    )?))
}

type SessionProofs = std::collections::BTreeMap<String, Vec<CloudAuthBaseline>>;

/// Capture once: these exact bytes supply both the proof and the private transfer.
pub(super) fn capture_credentials(
    sessions: &[session::Session],
    accounts: &[CloudAccount],
) -> Result<(Vec<CloudCredentialTransfer>, SessionProofs)> {
    let mut captured: Vec<(String, CloudCredentialTransfer)> = Vec::new();
    let mut proofs = std::collections::BTreeMap::new();
    for sess in sessions {
        let active = oauth_selection(sess)?.map(|(provider, _)| provider);
        let mut session_proofs = Vec::new();
        for (family, provider) in [
            ("claude", TransferProvider::Claude),
            ("openai", TransferProvider::OpenAi),
        ] {
            let Some(pin) = sess.account_pins.get(family) else {
                continue;
            };
            let snapshot = (|| -> Result<_> {
                let pin = match provider {
                    TransferProvider::Claude => account_pins::normalize_claude_pin(pin)?,
                    TransferProvider::OpenAi => account_pins::normalize_openai_pin(pin)?,
                };
                let payload = account_pins::export_cloud_pin(provider, &pin)?;
                Ok((
                    pin.record_id
                        .context("saved cloud account has no local record identity")?,
                    payload,
                ))
            })();
            let (record_id, payload) = match snapshot {
                Ok(snapshot) => snapshot,
                Err(_) if active != Some(provider) => continue,
                Err(error) => return Err(error),
            };
            let index = if let Some(index) = captured.iter().position(|(_, saved)| {
                saved.provider() == provider && saved.label() == payload.label()
            }) {
                anyhow::ensure!(
                    captured[index].0 == record_id,
                    "source account changed during credential capture; retry migration"
                );
                index
            } else {
                captured.push((record_id, payload));
                captured.len() - 1
            };
            let payload = &captured[index].1;
            session_proofs.push(CloudAuthBaseline {
                account: CloudAccount {
                    provider,
                    label: payload.label().into(),
                },
                fingerprint: credential_fingerprint(payload),
            });
        }
        proofs.insert(sess.id.clone(), session_proofs);
    }
    let mut payloads: Vec<_> = captured.into_iter().map(|(_, payload)| payload).collect();
    for account in accounts {
        if !payloads
            .iter()
            .any(|p| p.provider() == account.provider && p.label() == account.label)
        {
            payloads.push(transfer::export_cloud_account_at(
                &storage::jcode_dir()?,
                account.provider,
                Some(&account.label),
            )?);
        }
    }
    Ok((payloads, proofs))
}

pub(super) fn account_pin_proofs(sess: &session::Session) -> Result<Vec<CloudAuthBaseline>> {
    let (_, mut proofs) = capture_credentials(std::slice::from_ref(sess), &[])?;
    proofs
        .remove(&sess.id)
        .context("missing captured session proofs")
}

pub(super) fn set_pin_proofs(manifest: &mut MoveManifest, proofs: Vec<CloudAuthBaseline>) {
    if let Some(account) = &mut manifest.auth_account
        && let Some(proof) = proofs
            .iter()
            .find(|p| p.account.provider == account.provider)
    {
        *account = proof.account.clone();
    }
    manifest.auth_pin_proofs = proofs;
}

pub(super) fn send_credentials(
    target: &Target,
    host: &str,
    payload: &CloudCredentialTransfer,
) -> Result<CloudAuthBaseline> {
    let account = CloudAccount {
        provider: payload.provider(),
        label: payload.label().into(),
    };
    retry_ssh(host, "credential transfer", || {
        target.exchange_credentials(host, &account, Some(payload.as_bytes()), None)
    })?;
    Ok(CloudAuthBaseline {
        account,
        fingerprint: credential_fingerprint(payload),
    })
}

pub(super) fn rebind_account_pins(
    sess: &mut session::Session,
    proofs: &[CloudAuthBaseline],
) -> Result<()> {
    let active = oauth_selection(sess)?.map(|(provider, _)| provider);
    let mut pins = sess.account_pins.clone();
    for (family, provider) in [
        ("claude", TransferProvider::Claude),
        ("openai", TransferProvider::OpenAi),
    ] {
        let Some(pin) = pins.get(family) else {
            continue;
        };
        let required = active == Some(provider);
        if !required
            && !proofs
                .iter()
                .any(|proof| proof.account.provider == provider)
        {
            continue;
        }
        let binding = (|| -> Result<_> {
            let normalized = match provider {
                TransferProvider::Claude => account_pins::normalize_claude_pin(pin),
                TransferProvider::OpenAi => account_pins::normalize_openai_pin(pin),
            };
            let local = match normalized {
                Ok(local) => local,
                Err(_) => {
                    let mut matching = proofs
                        .iter()
                        .filter(|proof| proof.account.provider == provider);
                    let proof = matching
                        .next()
                        .context("incoming account pin has no credential proof")?;
                    if matching.next().is_some() {
                        bail!("incoming account pin has ambiguous credential proofs");
                    }
                    account_pins::rebind_cloud_pin(
                        provider,
                        &proof.account.label,
                        &proof.fingerprint,
                    )?
                }
            };
            Ok(local)
        })();
        match binding {
            Ok(local) => {
                pins.insert(family.into(), local);
            }
            Err(_) if !required => continue,
            Err(error) => return Err(error),
        }
    }
    sess.account_pins = pins;
    Ok(())
}

pub(super) fn prepare_return_session(
    target: &Target,
    host: &str,
    manifest: &MoveManifest,
    stage: &Path,
    keep_local_auth: bool,
) -> Result<session::Session> {
    let mut sess: session::Session = read_json(&stage.join("session.json"))?;
    anyhow::ensure!(
        sess.id == manifest.session_id,
        "returned transcript has the wrong session identity"
    );
    if keep_local_auth {
        step(
            "credentials",
            "keeping local OAuth credentials and session account selection",
        );
        let local = session::Session::load(&sess.id)?;
        sess.inherit_provider_route(&local);
        sess.model = local.model;
        sess.reasoning_effort = local.reasoning_effort;
        return Ok(sess);
    }
    let departure_path = baseline_path(&sess.id)?;
    let accounts = if departure_path.exists() {
        let value: serde_json::Value = read_json(&departure_path)?;
        let baselines = if value.is_array() {
            serde_json::from_value::<Vec<CloudAuthBaseline>>(value)?
        } else {
            vec![serde_json::from_value::<CloudAuthBaseline>(value)?]
        };
        baselines.into_iter().map(|b| b.account).collect::<Vec<_>>()
    } else if manifest.auth_accounts.is_empty() {
        manifest.auth_account.iter().cloned().collect()
    } else {
        manifest.auth_accounts.clone()
    };
    let mut returned = Vec::new();
    for account in accounts {
        step(
            "credentials",
            "bringing refreshed OAuth credentials back securely",
        );
        let family = match account.provider {
            TransferProvider::Claude => "claude",
            TransferProvider::OpenAi => "openai",
        };
        let pin = sess.account_pins.get(family).filter(|pin| {
            pin.label == account.label
                || manifest
                    .auth_pin_proofs
                    .iter()
                    .any(|hint| hint.account == account)
        });
        let expected_pin = pin.map(serde_json::to_string).transpose()?;
        let bytes = retry_ssh(host, "credential return", || {
            target.exchange_credentials(host, &account, None, expected_pin.as_deref())
        })?;
        import_return_credentials(&sess.id, &account, &bytes)?;
        returned.push(CloudAuthBaseline {
            account,
            fingerprint: format!("{:x}", Sha256::digest(&bytes)),
        });
    }
    // Source-side pin validation connects fresh return bytes to the archived account.
    let proofs = manifest
        .auth_pin_proofs
        .iter()
        .filter_map(|hint| returned.iter().find(|proof| proof.account == hint.account))
        .cloned()
        .collect::<Vec<_>>();
    rebind_account_pins(&mut sess, &proofs)?;
    Ok(sess)
}

pub(super) fn run_credentials(
    provider: &str,
    account: &str,
    export: bool,
    expected_pin: Option<&str>,
) -> Result<()> {
    let provider = provider.parse::<TransferProvider>()?;
    let home = storage::jcode_dir()?;
    if export {
        let payload = match expected_pin {
            Some(pin) => {
                let pin = serde_json::from_str(pin).context("invalid expected account pin")?;
                let payload = crate::auth::account_pins::export_cloud_pin(provider, &pin)?;
                anyhow::ensure!(
                    pin.record_id.is_some(),
                    "cloud export requires a saved account record"
                );
                payload.with_label(account)?
            }
            None => transfer::export_cloud_account_at(&home, provider, Some(account))?,
        };
        std::io::stdout().write_all(payload.as_bytes())?;
        std::io::stdout().flush()?;
    } else {
        let mut bytes = Vec::new();
        std::io::stdin()
            .take((transfer::MAX_TRANSFER_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        transfer::import_cloud_handoff_at(&home, provider, account, &bytes)?;
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct TransferredAccount {
    #[serde(flatten)]
    account: CloudAccount,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    record_id: Option<String>,
}

pub(super) fn record_transferred_accounts(
    sess: &session::Session,
    accounts: &[CloudAccount],
) -> Result<()> {
    let records = accounts
        .iter()
        .map(|account| {
            let pin = match sess
                .account_pins
                .get(account.provider.as_str())
                .filter(|pin| pin.label == account.label)
            {
                Some(pin) => pin.clone(),
                None => match account.provider {
                    TransferProvider::Claude => account_pins::claude_pin(&account.label)?,
                    TransferProvider::OpenAi => account_pins::openai_pin(&account.label)?,
                },
            };
            Ok(TransferredAccount {
                account: account.clone(),
                record_id: pin.record_id,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    storage::write_json_secret(&transferred_accounts_path(&sess.id)?, &records)
}

/// Rewrite only the exported copy; live cloud labels and defaults stay local.
pub(super) fn return_pin_proofs(
    sess: &mut session::Session,
) -> Result<(Vec<CloudAccount>, Vec<CloudAuthBaseline>)> {
    let path = transferred_accounts_path(&sess.id)?;
    let records: Vec<TransferredAccount> = if path.exists() {
        read_json(&path)?
    } else {
        Vec::new()
    };
    let selection = oauth_selection(sess)?;
    let active = selection.and_then(|(provider, label)| label.map(|_| provider));
    let mut proofs = if let Some((provider, _)) = selection
        && let Some(pin) = sess.account_pins.get(provider.as_str())
        && let Some(record_id) = &pin.record_id
    {
        let present = match provider {
            TransferProvider::Claude => crate::auth::claude::list_accounts()?
                .iter()
                .any(|account| account.record_id.as_ref() == Some(record_id)),
            TransferProvider::OpenAi => crate::auth::codex::list_accounts()?
                .iter()
                .any(|account| account.record_id.as_ref() == Some(record_id)),
        };
        if present {
            account_pin_proofs(sess)?
        } else {
            // A transcript needs no grant; retain the departed pin for credential export.
            let mut transcript = sess.clone();
            transcript.account_pins.remove(provider.as_str());
            account_pin_proofs(&transcript)?
        }
    } else {
        account_pin_proofs(sess)?
    };
    let mut unavailable = Vec::new();
    for (family, provider) in [
        ("claude", TransferProvider::Claude),
        ("openai", TransferProvider::OpenAi),
    ] {
        let Some(pin) = sess.account_pins.get_mut(family) else {
            continue;
        };
        let mut matches = records.iter().filter(|record| {
            record.account.provider == provider
                && record
                    .record_id
                    .as_ref()
                    .zip(pin.record_id.as_ref())
                    .is_some_and(|(saved, current)| saved == current)
        });
        if let Some(record) = matches.next() {
            anyhow::ensure!(
                matches.next().is_none(),
                "ambiguous transferred account record"
            );
            if let Some(proof) = proofs.iter_mut().find(|p| p.account.provider == provider)
                && proof.account != record.account
            {
                let payload = account_pins::export_cloud_pin(provider, pin)?
                    .with_label(&record.account.label)?;
                proof.fingerprint = credential_fingerprint(&payload);
                proof.account = record.account.clone();
            }
            pin.label = record.account.label.clone();
        } else {
            let mut departed = records.iter().filter(|record| {
                record.account.provider == provider
                    && record.account.label == pin.label
                    && record.record_id.is_some()
            });
            if let Some(record) = departed.next() {
                anyhow::ensure!(
                    departed.next().is_none(),
                    "ambiguous transferred account record"
                );
                // Guard credential export with the departed record; transcript-only returns need no grant.
                pin.record_id = record.record_id.clone();
                unavailable.push(provider);
            }
        }
    }
    proofs.retain(|proof| !unavailable.contains(&proof.account.provider));
    if let Some(provider) = active
        && let Some(pin) = sess.account_pins.get(provider.as_str())
    {
        let route = format!("{}-oauth@{}", provider.as_str(), pin.label);
        if let Some(model) = &sess.model
            && model.starts_with(&format!("{}-oauth@", provider.as_str()))
            && let Some((_, id)) = model.split_once(':')
        {
            sess.model = Some(format!("{route}:{id}"));
        }
        sess.route_api_method = Some(route);
    }
    Ok((
        records.into_iter().map(|record| record.account).collect(),
        proofs,
    ))
}

#[cfg(test)]
#[path = "cloud_account_pins_tests.rs"]
mod tests;
