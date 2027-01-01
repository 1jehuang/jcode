//! HTTP for direct Cloud chats runs on a shared gateway, not a user's machine.
//! Never inherit daemon proxies, cookies, backend credentials or private routes.
use anyhow::{Result, ensure};
use reqwest::{Client, RequestBuilder, Url, dns, redirect};
use std::{net::IpAddr, sync::Arc, time::Duration};

const PUBLIC_ONLY: &str =
    "Cloud web tools require a public HTTP or HTTPS URL on the standard port without credentials";

// IpAddr::is_global is unstable. Exclude special-use ranges as well as
// private networks, link-local services, multicast and transition prefixes.
fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !matches!(
            ip.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16] // Azure platform virtual address
        ),
        IpAddr::V6(ip) => {
            // Only global unicast (2000::/3), excluding special assignments,
            // documentation and 6to4. This also excludes IPv4-mapped addresses.
            let [a, b, ..] = ip.segments();
            (0x2000..=0x3fff).contains(&a)
                && !matches!(
                    (a, b),
                    (0x2001, 0..=0x1ff | 0xdb8) | (0x2002, _) | (0x3fff, 0..=0xfff)
                )
        }
    }
}

fn public_url(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && match url.host() {
            // Numeric hosts skip the DNS resolver, including on redirects.
            Some(url::Host::Ipv4(ip)) => public_ip(ip.into()),
            Some(url::Host::Ipv6(ip)) => public_ip(ip.into()),
            Some(url::Host::Domain(host)) => {
                let name = host.trim_end_matches('.');
                name.contains('.')
                    && ![".localhost", ".local", ".internal", ".home.arpa"]
                        .iter()
                        .any(|suffix| name.ends_with(suffix))
            }
            None => false,
        }
}

struct PublicDns;

impl dns::Resolve for PublicDns {
    fn resolve(&self, name: dns::Name) -> dns::Resolving {
        Box::pin(async move {
            // Use an absolute DNS name, not the gateway's search domains. Give
            // the connector only checked addresses, never a second lookup.
            let host = format!("{}.", name.as_str().trim_end_matches('.'));
            let addresses: Vec<_> = tokio::net::lookup_host((host.as_str(), 0))
                .await?
                .filter(|addr| public_ip(addr.ip()))
                .collect();
            if addresses.is_empty() {
                return Err(PUBLIC_ONLY.into());
            }
            Ok(Box::new(addresses.into_iter()) as dns::Addrs)
        })
    }
}

fn builder() -> reqwest::ClientBuilder {
    Client::builder()
        .no_proxy()
        .referer(false)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .dns_resolver(Arc::new(PublicDns))
        .redirect(redirect::Policy::custom(|attempt| {
            if !public_url(attempt.url()) {
                return attempt.error(PUBLIC_ONLY);
            }
            redirect::Policy::limited(8).redirect(attempt)
        }))
}

/// Only for fixed, keyless search endpoints. User-supplied URLs must use `get`.
pub(super) fn client() -> Result<Client> {
    Ok(builder().build()?)
}

pub(super) fn get(url: &str) -> Result<RequestBuilder> {
    let url = Url::parse(url)?;
    ensure!(public_url(&url), PUBLIC_ONLY);
    Ok(client()?.get(url))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    #[test]
    fn only_public_web_destinations_are_accepted() {
        for url in [
            "https://docs.example.org:443/start",
            "http://1.1.1.1/",
            "https://[2606:4700:4700::1111]/",
        ] {
            assert!(public_url(&Url::parse(url).unwrap()), "{url}");
        }
        for url in [
            "file:///not-a-web-page",
            "https://name:password@example.org/",
            "https://example.org:8443/",
            "http://localhost/",
            "http://host.localhost./",
            "http://service.internal/",
            "http://0.0.0.0/",
            "http://127.1/",
            "http://10.0.0.1/",
            "http://100.64.0.1/",
            "http://169.254.169.254/",
            "http://172.31.255.254/",
            "https://192.168.1.1/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fd00::1]/",
            "http://[fe80::1]/",
            "http://[2002:7f00:1::]/",
        ] {
            assert!(get(url).is_err(), "{url}");
        }
    }

    #[tokio::test]
    async fn redirects_recheck_the_destination_before_connecting() -> Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        // Only this test client maps the public-looking origin to our fixture.
        let client = builder()
            .resolve("docs.example.test", listener.local_addr()?)
            .build()?;
        let server = tokio::spawn(async move {
            for location in ["/next", "http://127.0.0.1/private"] {
                let (mut socket, _) = listener.accept().await?;
                let mut lines = BufReader::new(&mut socket).lines();
                while let Some(line) = lines.next_line().await? {
                    if line.is_empty() {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(response.as_bytes()).await?;
            }
            Ok::<_, anyhow::Error>(())
        });
        let error = client
            .get("http://docs.example.test/")
            .send()
            .await
            .unwrap_err();
        assert!(error.is_redirect(), "{error:?}");
        assert_eq!(error.url().unwrap().path(), "/next");
        server.await??;
        Ok(())
    }
}
