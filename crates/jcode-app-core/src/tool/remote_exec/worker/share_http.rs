//! Dedicated account exchange and HTTP/1.1 upgrade. Never use the TUI's
//! bootstrap, grant cache, fallback URLs, provider discovery or vault upload.
use super::{DEFAULT_SERVERLESS_URL, Device, Login, SIGN_IN_CHANGED, SecretString, Wire};
use crate::serverless_client::GrantExchange;
use jcode_serverless::auth_proxy::GRANT_HEADER;
use jcode_serverless::gateway::{
    CAP_ENV_STATUS_V1, CAP_WORKER_WIRE_V1, CAPABILITIES_HEADER, DeviceCheck, DeviceLease,
    DeviceScope, ENV_NAME_HEADER, MOBILE_DEVICE_PATH, MOBILE_DEVICE_PROTOCOL, MOBILE_SHARE_HEADER,
    MobileDevice, WORKDIR_HEADER, WorkerCapabilities,
};
use reqwest::header::{CONNECTION, HeaderValue, UPGRADE};
use reqwest::{Client, RequestBuilder, Response, StatusCode, Upgraded, Version};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_BODY: usize = 64 * 1024;
const BAD_GRANT: Failure = Failure::Stop("Invalid or mismatched Jcode Cloud worker grant");
const BAD_UPGRADE: Failure = Failure::Stop("Expected the Jcode Cloud device upgrade");

// Only static messages can cross this boundary. Never show an HTTP diagnostic,
// error page or echoed account credential on the local terminal.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Retry,
    Conflict,
    Stop(&'static str),
}

impl From<reqwest::Error> for Failure {
    fn from(error: reqwest::Error) -> Self {
        if error.is_builder() {
            Self::Stop("Invalid device request")
        } else {
            Self::Retry
        }
    }
}

pub(super) fn client() -> anyhow::Result<Client> {
    Client::builder()
        .use_rustls_tls()
        .tls_built_in_native_certs(false)
        .https_only(true)
        .http1_only()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .tcp_keepalive(Duration::from_secs(30))
        .tcp_keepalive_interval(Duration::from_secs(10))
        .build()
        .map_err(|_| anyhow::anyhow!("Could not initialize the device HTTPS client"))
}

fn exchange(client: &Client, token: &SecretString) -> RequestBuilder {
    client
        .post(format!("{DEFAULT_SERVERLESS_URL}/v1/auth/exchange"))
        .json(&serde_json::json!({
            "account_token": token.expose(), "provider": "worker", "credentials": {}
        }))
}

fn expect(response: &Response, expected: StatusCode) -> Result<(), Failure> {
    let status = response.status();
    if response.version() != Version::HTTP_11 {
        return Err(BAD_UPGRADE);
    }
    if status == expected {
        return Ok(());
    }
    Err(match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Failure::Stop(
            "Jcode Cloud refused device authorization. Check your sign-in with `jcode account login`.",
        ),
        StatusCode::CONFLICT if expected == StatusCode::SWITCHING_PROTOCOLS => Failure::Conflict,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::INTERNAL_SERVER_ERROR => Failure::Retry,
        s if crate::network_retry::transient_gateway_status(s.as_u16()) => Failure::Retry,
        _ => Failure::Stop("Jcode Cloud rejected the device request"),
    })
}

async fn grant(mut response: Response, tenant: &str) -> Result<(HeaderValue, SystemTime), Failure> {
    expect(&response, StatusCode::OK)?;
    if response
        .content_length()
        .is_some_and(|len| len > MAX_BODY as u64)
    {
        return Err(BAD_GRANT);
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if chunk.len() > MAX_BODY - body.len() {
            return Err(BAD_GRANT);
        }
        body.extend_from_slice(&chunk);
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| BAD_GRANT)?
        .as_secs();
    checked_grant(&body, tenant, now)
}

// Check consistency and freshness locally. Only the gateway can verify the
// signature. It must verify both the grant and the bearer before sending 101.
fn checked_grant(
    body: &[u8],
    tenant: &str,
    now: u64,
) -> Result<(HeaderValue, SystemTime), Failure> {
    if !body.trim_ascii_start().starts_with(b"{") {
        return Err(BAD_GRANT);
    }
    let ex: GrantExchange = serde_json::from_slice(body).map_err(|_| BAD_GRANT)?;
    let (payload, signature) = ex.grant.rsplit_once('.').ok_or(BAD_GRANT)?;
    let expires = payload
        .strip_prefix(tenant)
        .and_then(|s| s.strip_prefix(":worker:"))
        .ok_or(BAD_GRANT)?
        .parse::<u64>()
        .map_err(|_| BAD_GRANT)?;
    if ex.tenant_id != tenant
        || ex.provider != "worker"
        || ex.imported_providers != 0
        || ex.expires_in == 0
        || expires <= now
        || expires > now.saturating_add(3660)
        || signature.len() != 64
        || !signature.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(BAD_GRANT);
    }
    let mut grant = HeaderValue::from_str(&ex.grant).map_err(|_| BAD_GRANT)?;
    grant.set_sensitive(true);
    let expiry = expires.min(now.saturating_add(ex.expires_in));
    let until = UNIX_EPOCH
        .checked_add(Duration::from_secs(expiry))
        .ok_or(BAD_GRANT)?;
    Ok((grant, until))
}

pub(super) fn upgrade(
    client: &Client,
    device: &Device,
    token: &SecretString,
    grant: HeaderValue,
) -> Result<RequestBuilder, Failure> {
    let mut request = client
        .post(format!("{DEFAULT_SERVERLESS_URL}{MOBILE_DEVICE_PATH}"))
        .version(Version::HTTP_11)
        .bearer_auth(token.expose())
        .header(GRANT_HEADER, grant)
        .header(DeviceLease::HEADER, DeviceLease::VERSION)
        .header(UPGRADE, MOBILE_DEVICE_PROTOCOL)
        .header(CONNECTION, "Upgrade")
        .header(
            CAPABILITIES_HEADER,
            format!("{CAP_ENV_STATUS_V1},{CAP_WORKER_WIRE_V1}"),
        )
        .header(ENV_NAME_HEADER, &device.name)
        .header(WORKDIR_HEADER, device.workdir.as_bytes())
        .header(MOBILE_SHARE_HEADER, device.scope.as_str());
    if device.scope != DeviceScope::Owner {
        return Ok(request);
    }
    let mut offer = match device.receipts.origin() {
        Some(id) => HeaderValue::from_str(&format!("v1:{id}")).map_err(|_| BAD_UPGRADE)?,
        None => HeaderValue::from_static("v1"),
    };
    offer.set_sensitive(true);
    if device.slot.is_some() {
        request = request.header(MobileDevice::DRAIN_HEADER, "v1");
    }
    Ok(request
        .header(MobileDevice::RECEIPT_HEADER, offer)
        .header(MobileDevice::JOB_HEADER, "v1"))
}

pub(super) async fn upgraded(
    response: Response,
    device: &Device,
    expires: SystemTime,
) -> Result<(Upgraded, Wire, DeviceLease), Failure> {
    expect(&response, StatusCode::SWITCHING_PROTOCOLS)?;
    let mut protocol = response.headers().get_all(UPGRADE).iter();
    let mut connection = response.headers().get_all(CONNECTION).iter();
    if !protocol.next().is_some_and(|v| v == MOBILE_DEVICE_PROTOCOL)
        || protocol.next().is_some()
        || !connection
            .next()
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"upgrade"))
        || connection.next().is_some()
    {
        return Err(BAD_UPGRADE);
    }
    let mut wire = Wire::Json;
    let mut renewal = response.headers().get_all(DeviceLease::HEADER).iter();
    let renewable = match renewal.next() {
        None => false,
        Some(value) if value == DeviceLease::VERSION && renewal.next().is_none() => true,
        _ => return Err(BAD_UPGRADE),
    };
    let lease = DeviceLease::new(expires, renewable);
    for value in response.headers().get_all(WorkerCapabilities::WIRE_HEADER) {
        wire.acknowledge(value.as_bytes())
            .map_err(|_| BAD_UPGRADE)?;
    }
    let mut offered = response
        .headers()
        .get_all(MobileDevice::RECEIPT_HEADER)
        .iter();
    let socket = if let Some(value) = offered.next() {
        let text = value.to_str().map_err(|_| BAD_UPGRADE)?;
        let id = uuid::Uuid::parse_str(text).map_err(|_| BAD_UPGRADE)?;
        if device.scope != DeviceScope::Owner
            || offered.next().is_some()
            || id.get_version_num() != 4
            || id.to_string() != text
            || device.receipts.origin() == Some(id)
        {
            return Err(BAD_UPGRADE);
        }
        Some(id)
    } else {
        None
    };
    let mut jobs = response.headers().get_all(MobileDevice::JOB_HEADER).iter();
    let running = match jobs.next() {
        None => false,
        Some(value) if value == "v1" && socket.is_some() && jobs.next().is_none() => true,
        _ => return Err(BAD_UPGRADE),
    };
    let mut drain = response
        .headers()
        .get_all(MobileDevice::DRAIN_HEADER)
        .iter();
    let negotiated = match drain.next() {
        None => false,
        Some(value)
            if value == "v1"
                && socket.is_some()
                && device.slot.is_some()
                && drain.next().is_none() =>
        {
            true
        }
        _ => return Err(BAD_UPGRADE),
    };
    // Hyper preserves any frame bytes that followed the headers in one read.
    let stream = response.upgrade().await?;
    if let Some(slot) = &device.slot {
        slot.accepted(negotiated);
    }
    match socket {
        Some(id) => device.receipts.connected(id, lease.clone(), running),
        None => device.receipts.clear(), // Legacy peer or downgraded connection.
    }
    Ok((stream, wire, lease))
}

pub(super) async fn connect(
    client: &Client,
    device: &Device,
    login: &Login,
    token: SecretString,
) -> Result<(Upgraded, Wire, DeviceLease), Failure> {
    let response = exchange(client, &token).send().await?;
    let (grant, expires) = grant(response, &login.tenant).await?;
    login
        .refresh()
        .map_err(|_| Failure::Stop(SIGN_IN_CHANGED))?;
    let response = upgrade(client, device, &token, grant)?.send().await?;
    upgraded(response, device, expires).await
}

/// Recheck only the original login. No new device upgrade, vault import,
/// transport messages or command dispatch. Never log the exchange response.
pub(super) async fn renew(login: &Login, awake: super::Awake) -> DeviceCheck {
    let Ok(token) = login.refresh() else {
        return DeviceCheck::Denied;
    };
    let Ok(client) = client() else {
        return DeviceCheck::Unavailable;
    };
    let checked = async {
        let response = exchange(&client, &token).send().await?;
        grant(response, &login.tenant).await
    }
    .await;
    if awake.resumed() || login.refresh().is_err() {
        return DeviceCheck::Denied;
    }
    match checked {
        Ok((_, expires)) => DeviceCheck::Confirmed(expires),
        Err(Failure::Retry) => DeviceCheck::Unavailable,
        Err(_) => DeviceCheck::Denied,
    }
}

#[cfg(test)]
#[path = "share_http_tests.rs"]
mod tests;
