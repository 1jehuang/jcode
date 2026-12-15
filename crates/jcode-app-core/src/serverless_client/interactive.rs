use super::*;

/// Run an interactive SSH-free serverless session for any signed-in Jcode
/// account user.
pub async fn run_interactive_session(
    gateway_url: &str,
    provider: &str,
    session_id: Option<String>,
) -> Result<()> {
    let account_token = crate::subscription_catalog::configured_api_key().ok_or_else(|| {
        anyhow::anyhow!(
            "No Jcode account token found. Run `jcode account login` first (free accounts supported)."
        )
    })?;
    refresh_local_oauth_accounts().await;
    let (creds, vault_keys, api_slots) = collect_local_byok_upload();
    anyhow::ensure!(!creds.is_empty(), "{NO_LOCAL_PROVIDER_ACCOUNT}");
    let routing = routing_manifest::collect(&creds, &vault_keys, &api_slots);
    let provider = if provider.eq_ignore_ascii_case("auto") || provider.trim().is_empty() {
        "anthropic"
    } else {
        provider
    };

    let exch =
        exchange_grant_with_routing(gateway_url, &account_token, provider, creds, Some(routing))
            .await?;
    let session_id = session_id.unwrap_or_else(|| {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format!("sess_{ts}")
    });

    // Attach a reverse exec-worker so workspace tools execute on this machine.
    // It registers as a named execution environment (hostname, or
    // JCODE_EXEC_ENV_NAME), next to any others such as jcode-cloud.
    let worker_task = if gateway_url.starts_with("http://") || gateway_url.starts_with("https://") {
        let addr = gateway_url.to_string();
        let sid = session_id.clone();
        let grant = exch.grant.clone();
        let cwd =
            std::env::current_dir().context("could not determine reverse-worker workspace")?;
        Some(tokio::spawn(async move {
            if let Err(error) =
                crate::tool::remote_exec::connect_worker_to_gateway(&addr, &sid, &grant, Some(&cwd))
                    .await
            {
                crate::logging::warn(&format!("Reverse execution worker disconnected: {error}"));
            }
        }))
    } else {
        None
    };

    eprintln!(
        "Connected to Jcode Serverless Runtime ({gateway_url}) as tenant `{}` · session `{session_id}` · provider `{}` (imported {} BYOK key(s))",
        exch.tenant_id, exch.provider, exch.imported_providers
    );
    eprintln!("Type a prompt and press Enter (Ctrl-D or `/quit` to exit).");

    let stdin = io::stdin();
    let mut stdout = io::stdout();
    loop {
        print!("\n> ");
        stdout.flush()?;
        let mut line = String::new();
        if stdin.read_line(&mut line)? == 0 {
            break;
        }
        let prompt = line.trim();
        if prompt.is_empty() {
            continue;
        }
        if prompt == "/quit" || prompt == "/exit" {
            break;
        }
        match send_turn(
            gateway_url,
            &session_id,
            &exch.grant,
            &exch.provider,
            prompt,
        )
        .await
        {
            Ok(reply) => println!("\n{reply}"),
            Err(err) => eprintln!("\nerror: {err}"),
        }
    }

    if let Some(task) = worker_task {
        task.abort();
    }
    Ok(())
}
