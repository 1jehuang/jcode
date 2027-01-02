//! Interactive MCP OAuth login: client registration, PKCE and the loopback
//! callback. Hook as a child of oauth.rs.
use super::*;

#[derive(Deserialize)]
struct RegistrationResponse {
    client_id: String,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

// Field order matches the legacy JSON map. Arrays and redirect URI are borrowed
// or stack-owned, avoiding an additional owned JSON metadata tree.
pub(super) fn registration_request(redirect_uri: &str) -> impl Serialize + '_ {
    #[derive(Serialize)]
    struct Request<'a> {
        client_name: &'static str,
        client_uri: &'static str,
        grant_types: [&'static str; 2],
        redirect_uris: [&'a str; 1],
        response_types: [&'static str; 1],
        token_endpoint_auth_method: &'static str,
    }
    Request {
        client_name: "jcode",
        client_uri: "https://github.com/1jehuang/jcode",
        grant_types: ["authorization_code", "refresh_token"],
        redirect_uris: [redirect_uri],
        response_types: ["code"],
        token_endpoint_auth_method: "none",
    }
}

async fn register_client(
    endpoint: &str,
    redirect_uri: &str,
    local: bool,
) -> Result<RegistrationResponse> {
    let endpoint = checked_url(endpoint, local)?;
    let response = http_for(&endpoint)?
        .post(endpoint)
        .json(&registration_request(redirect_uri))
        .send()
        .await
        .map_err(|_| anyhow::anyhow!("OAuth client registration request failed"))?;
    if !response.status().is_success() {
        bail!(
            "OAuth client registration returned HTTP {}",
            response.status()
        );
    }
    let client: RegistrationResponse = serde_json::from_slice(&response_bytes(response).await?)
        .map_err(|_| anyhow::anyhow!("OAuth client registration returned invalid JSON"))?;
    if client.client_id.is_empty()
        || client
            .token_endpoint_auth_method
            .as_deref()
            .is_some_and(|method| method != "none")
    {
        bail!("OAuth registration did not provide a public client");
    }
    Ok(client)
}

pub(super) fn pkce_pair() -> (String, String) {
    let bytes: [u8; 32] = rand::random();
    let verifier = URL_SAFE_NO_PAD.encode(bytes);
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

pub enum BrowserMode {
    Open,
    Print,
}

// Invalid local requests are ignored, including error callbacks with the wrong
// state. Bound method, callback path, duplicate fields and optional RFC 9207
// issuer checks to this flow before interpreting any provider response.
pub(super) fn callback_result(
    target: &str,
    state: &str,
    meta: &AuthServerMetadata,
) -> Result<Option<String>> {
    if !target.starts_with("/callback?") {
        return Ok(None);
    }
    let callback = url::Url::parse(&format!("http://127.0.0.1{target}"))
        .map_err(|_| anyhow::anyhow!("invalid OAuth callback"))?;
    if callback.path() != "/callback" || callback.fragment().is_some() {
        return Ok(None);
    }
    let mut values = BTreeMap::new();
    for (key, value) in callback.query_pairs() {
        if matches!(key.as_ref(), "state" | "code" | "error" | "iss")
            && values
                .insert(key.into_owned(), value.into_owned())
                .is_some()
        {
            return Ok(None);
        }
    }
    if values.get("state").map(String::as_str) != Some(state) {
        return Ok(None);
    }
    match values.get("iss") {
        // RFC 9207 compares exactly. Tolerate only a trailing-slash difference,
        // which origin-issuer servers (MCP 2025-03-26) are inconsistent about.
        Some(issuer) if issuer.trim_end_matches('/') != meta.issuer.trim_end_matches('/') => {
            bail!("OAuth callback issuer mismatch")
        }
        None if meta.authorization_response_iss_parameter_supported => {
            bail!("OAuth callback missing issuer")
        }
        _ => (),
    }
    if values.contains_key("error") {
        bail!("OAuth authorization was denied or cancelled");
    }
    Ok(values.remove("code").filter(|code| !code.is_empty()))
}

async fn callback_request(stream: &mut tokio::net::TcpStream) -> Result<Option<String>> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let count = stream.read(&mut chunk).await?;
        if count == 0 {
            return Ok(None);
        }
        bytes.extend_from_slice(&chunk[..count]);
        if bytes.len() > MAX_CALLBACK_BYTES {
            return Ok(None);
        }
        if bytes.windows(4).any(|part| part == b"\r\n\r\n") {
            break;
        }
    }
    let Some(line) = bytes.split(|byte| *byte == b'\n').next() else {
        return Ok(None);
    };
    let Ok(line) = std::str::from_utf8(line) else {
        return Ok(None);
    };
    let parts = line.split_whitespace().collect::<Vec<_>>();
    if parts.len() != 3 || parts[0] != "GET" || !matches!(parts[2], "HTTP/1.0" | "HTTP/1.1") {
        return Ok(None);
    }
    Ok(Some(parts[1].to_owned()))
}

async fn wait_for_callback(
    listener: tokio::net::TcpListener,
    state: &str,
    meta: &AuthServerMetadata,
) -> Result<String> {
    use tokio::io::AsyncWriteExt;
    loop {
        let (mut stream, peer) = listener.accept().await?;
        if !peer.ip().is_loopback() {
            continue;
        }
        let target =
            tokio::time::timeout(Duration::from_secs(2), callback_request(&mut stream)).await;
        let result = match target {
            Ok(Ok(Some(target))) => callback_result(&target, state, meta),
            _ => Ok(None),
        };
        let success = matches!(&result, Ok(Some(_)));
        let (status, body) = if success {
            ("200 OK", "Login complete. Return to jcode.")
        } else {
            ("400 Bad Request", "Invalid or unsuccessful OAuth callback.")
        };
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        // The authorization code remains valid even if the browser disconnects
        // before receiving this cosmetic acknowledgement.
        match tokio::time::timeout(
            Duration::from_secs(2),
            stream.write_all(response.as_bytes()),
        )
        .await
        {
            Ok(Ok(())) => (),
            Ok(Err(_)) => crate::logging::debug("OAuth callback acknowledgement connection closed"),
            Err(_) => crate::logging::debug("OAuth callback acknowledgement timed out"),
        }
        match result {
            Ok(Some(code)) => return Ok(code),
            Err(error) => return Err(error),
            Ok(None) => (),
        }
    }
}

/// Explicit interactive login. `on_url` receives the authorization URL once it
/// is ready, even in `Print` mode. Only this API can open a browser. The supplied
/// URL contains state, so callers must show it intentionally, not log it.
pub async fn login(mcp_url: &str, browser: BrowserMode, on_url: impl FnOnce(&str)) -> Result<()> {
    login_for(
        Target::url(mcp_url),
        &LoginOptions::default(),
        browser,
        on_url,
    )
    .await
}

/// Client settings from a server's `oauth` config (Claude Code compatible).
#[derive(Debug, Clone, Default)]
pub struct LoginOptions {
    /// Pre-registered public client, for servers without dynamic registration
    /// (Slack). Used with PKCE and no client secret.
    pub client_id: Option<String>,
    /// Fixed loopback callback port matching the client's registered redirect
    /// URI. The redirect then uses `localhost`, as Claude Code does.
    pub callback_port: Option<u16>,
}

impl LoginOptions {
    pub fn from_config(config: Option<&crate::mcp::McpOAuthConfig>) -> Self {
        Self {
            client_id: config
                .and_then(|config| config.client_id.as_deref())
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            callback_port: config
                .and_then(|config| config.callback_port)
                .filter(|port| *port != 0),
        }
    }
}

/// `login` for one configured server, honoring its OAuth client settings.
pub async fn login_for(
    target: Target<'_>,
    options: &LoginOptions,
    browser: BrowserMode,
    on_url: impl FnOnce(&str),
) -> Result<()> {
    let mcp_url = target.url;
    validate_mcp_url(mcp_url)?;
    let path = store_path()?;
    let key = target.keys().remove(0);
    let initial_generation = generation(&load_store_at(&path)?, &key);
    let discovery = discover(mcp_url).await?;
    let listener = crate::auth::oauth::bind_callback_listener(options.callback_port.unwrap_or(0))
        .context("could not bind OAuth loopback callback")?;
    let host = if options.callback_port.is_some() {
        "localhost"
    } else {
        "127.0.0.1"
    };
    let redirect_uri = format!("http://{host}:{}/callback", listener.local_addr()?.port());
    let client_id = if let Some(client_id) = &options.client_id {
        client_id.clone()
    } else {
        if discovery
            .auth_server
            .token_endpoint_auth_methods_supported
            .as_ref()
            .is_some_and(|methods| !methods.iter().any(|method| method == "none"))
        {
            bail!(
                "authorization server does not support public OAuth clients; configure oauth.clientId for this MCP server"
            );
        }
        let registration_endpoint = discovery.auth_server.registration_endpoint.as_deref()
            .context("authorization server does not support dynamic registration; configure oauth.clientId or static authorization instead")?;
        register_client(registration_endpoint, &redirect_uri, discovery.local)
            .await?
            .client_id
    };
    let (verifier, challenge) = pkce_pair();
    let state = URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>());
    let mut auth_url = checked_url(
        &discovery.auth_server.authorization_endpoint,
        discovery.local,
    )?;
    // Metadata query parameters must not supply duplicates of our security
    // fields. Preserve other endpoint parameters, e.g. provider tenant hints.
    if auth_url.query_pairs().any(|(key, _)| {
        matches!(
            key.as_ref(),
            "response_type"
                | "client_id"
                | "redirect_uri"
                | "code_challenge"
                | "code_challenge_method"
                | "state"
                | "resource"
                | "scope"
        )
    }) {
        bail!("authorization endpoint contains reserved OAuth parameters");
    }
    {
        let mut query = auth_url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state);
        if !discovery.legacy {
            query.append_pair("resource", &discovery.resource);
        }
        if let Some(scope) = &discovery.scope {
            query.append_pair("scope", scope);
        }
    }
    let auth_url = auth_url.to_string();
    on_url(&auth_url);
    if matches!(browser, BrowserMode::Open) && open::that(&auth_url).is_err() {
        // on_url already presented the URL, so manual opening still works.
        crate::logging::warn(
            "Could not open OAuth browser; open the displayed authorization URL manually",
        );
    }
    let code = tokio::time::timeout(
        LOGIN_TIMEOUT,
        wait_for_callback(listener, &state, &discovery.auth_server),
    )
    .await
    .context("timed out waiting for OAuth browser login")??;
    let mut entry = StoredOAuth {
        client_id,
        token_endpoint: discovery.auth_server.token_endpoint,
        scope: discovery.scope,
        resource: Some(discovery.resource),
        legacy_auth: discovery.legacy,
        ..Default::default()
    };
    let token = post_token(
        &entry,
        mcp_url,
        vec![
            ("grant_type", "authorization_code".to_string()),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("code_verifier", verifier),
        ],
    )
    .await?;
    apply_token(&mut entry, token)?;
    let _guard = lock_store(&path).await?;
    let mut store = load_store_at(&path)?;
    if generation(&store, &key) != initial_generation {
        bail!("OAuth login was superseded by logout or a newer login; retry login");
    }
    store.servers.insert(key.clone(), entry);
    advance_generation(&mut store, &key)?;
    save_store_at(&path, &store)
}
