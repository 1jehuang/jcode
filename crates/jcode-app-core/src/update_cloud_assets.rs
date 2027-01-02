//! The public GitHub release is the sole source of unattended upgrades. Never
//! use a URL, tag, checksum, archive path or executable supplied by a gateway.
use super::*;
use anyhow::ensure;
use reqwest::blocking::Client;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Write;

pub(super) type Digests = BTreeMap<String, String>;

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("jcode-updater")
        .timeout(UPDATE_CHECK_TIMEOUT)
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            // The unauthenticated API never redirects. Assets get exactly one
            // HTTPS hop from github.com to the official release CDN.
            if let [from] = attempt.previous()
                && from.host_str() == Some("github.com")
                && release_cdn(attempt.url())
            {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()?)
}

pub(super) fn release_cdn(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.host_str() == Some("release-assets.githubusercontent.com")
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

pub(super) fn releases(client: &Client) -> Result<Vec<update_stable::ListedRelease>> {
    let response = client
        .get(format!(
            "https://api.github.com/repos/{GITHUB_REPO}/releases?per_page=100"
        ))
        .send()?;
    if let Some(error) = rate_limit_error(&response) {
        return Err(error);
    }
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "Release catalog unavailable"
    );
    Ok(serde_json::from_reader(response.take(8 * 1024 * 1024))?)
}

pub(super) fn asset_name(tag: &str) -> String {
    if cfg!(windows) && !is_prerelease_tag(tag) {
        get_asset_name().to_owned()
    } else {
        format!("{}.tar.gz", get_asset_name().trim_end_matches(".exe"))
    }
}

pub(super) fn asset_url(tag: &str, name: &str) -> String {
    format!("https://github.com/{GITHUB_REPO}/releases/download/{tag}/{name}")
}

fn download(client: &Client, tag: &str, name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut request = client.get(asset_url(tag, name));
    if name != "SHA256SUMS" {
        request = request.timeout(DOWNLOAD_ATTEMPT_TIMEOUT);
    }
    let response = request.send()?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "Cannot fetch {name}"
    );
    let mut bytes = Vec::new();
    response.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        !bytes.is_empty() && bytes.len() as u64 <= limit,
        "Invalid {name} size"
    );
    Ok(bytes)
}

pub(super) fn digest(mut source: impl Read, mut output: impl Write) -> Result<String> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 64 * 1024];
    loop {
        let len = source.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        hash.update(&buffer[..len]);
        output.write_all(&buffer[..len])?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

/// The Unix checksum covers the *archive*, not the installed wrapper or its
/// payload. Hash each member of the verified original release independently.
pub(super) fn official_files(client: &Client, tag: &str, dest: Option<&Path>) -> Result<Digests> {
    let name = asset_name(tag);
    let sums = String::from_utf8(download(client, tag, "SHA256SUMS", 64 * 1024)?)?;
    let expected = jcode_update_core::parse_sha256sums(&sums)?
        .remove(&name)
        .context("Missing platform checksum")?;
    if dest.is_none() && name.ends_with(".exe") {
        return Ok(Digests::from([(build::binary_name().to_owned(), expected)]));
    }
    let bytes = download(client, tag, &name, 256 * 1024 * 1024)?;
    verify_asset_checksum_text(&sums, &name, &bytes)?;
    payload(&bytes, name.ends_with(".tar.gz"), dest)
}

/// No archive-selected paths, links, permissions or overwrite operations.
pub(super) fn payload(bytes: &[u8], archive: bool, dest: Option<&Path>) -> Result<Digests> {
    let mut files = Digests::new();
    let mut add = |name: &str, reader: &mut dyn Read| -> Result<()> {
        ensure!(!files.contains_key(name), "Duplicate release file");
        let hash = if let Some(dir) = dest {
            let path = dir.join(name);
            let hash = digest(reader, fs::File::create_new(&path)?)?;
            crate::platform::set_permissions_executable(&path)?;
            hash
        } else {
            digest(reader, std::io::sink())?
        };
        files.insert(name.to_owned(), hash);
        Ok(())
    };
    if archive {
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(bytes));
        let binary = format!("{}.bin", get_asset_name());
        for entry in tar.entries()? {
            let mut entry = entry?;
            ensure!(
                entry.header().entry_type().is_file()
                    && (1..=512 * 1024 * 1024).contains(&entry.size()),
                "Invalid release entry"
            );
            let path = entry.path()?;
            let name = if path.as_ref() == Path::new(get_asset_name()) {
                build::binary_name()
            } else if path.as_ref() == Path::new(&binary) {
                binary.as_str()
            } else {
                anyhow::bail!("Unexpected release entry")
            };
            add(name, &mut entry)?;
        }
    } else {
        add(build::binary_name(), &mut std::io::Cursor::new(bytes))?;
    }
    ensure!(
        files.contains_key(build::binary_name()),
        "Missing release executable"
    );
    Ok(files)
}
