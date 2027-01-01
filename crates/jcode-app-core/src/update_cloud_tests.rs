use super::*;
use crate::config::UpdateChannel::{Main, Preview, Stable};
use update_stable::ListedRelease;

fn release(tag: &str) -> ListedRelease {
    let assets = [assets::asset_name(tag), "SHA256SUMS".to_owned()]
        .into_iter()
        .map(|name| GitHubAsset {
            browser_download_url: assets::asset_url(tag, &name),
            name,
            _size: 100,
        })
        .collect();
    ListedRelease {
        draft: false,
        prerelease: is_prerelease_tag(tag),
        release: GitHubRelease {
            tag_name: tag.into(),
            _name: None,
            _html_url: String::new(),
            _published_at: Some("2026-12-02T00:00:00Z".into()),
            assets,
            _target_commitish: String::new(),
        },
    }
}

#[test]
fn publication_is_same_channel_forward_only_and_from_fixed_source() {
    for tag in [
        "v9.0.0+local",
        "main-123",
        "selfdev-linux-123",
        "v1.2.3/../x",
        "v2.1.3-preview.9",
        "v1.0.0",
    ] {
        assert!(candidate(vec![release(tag)], "v1.1.0", Stable).is_none());
    }
    let mut foreign = release("v3.0.0");
    foreign.release.assets[0].browser_download_url = "https://example.com/fake".into();
    let mut draft = release("v3.1.0");
    draft.draft = true;
    assert_eq!(
        candidate(vec![foreign, draft, release("v1.2.0")], "v1.1.0", Stable).as_deref(),
        Some("v1.2.0")
    );
    assert!(candidate(vec![release("v3.1.0")], "v1.0.0", Main).is_none());
    assert_eq!(
        candidate(
            vec![release("v3.1.0"), release("v2.1.0-preview.2")],
            "v2.1.0-preview.1",
            Preview
        )
        .as_deref(),
        Some("v2.1.0-preview.2")
    );
    for url in [
        "http://release-assets.githubusercontent.com",
        "https://release-assets.githubusercontent.com.example",
        "https://release-assets.githubusercontent.com:8080",
        "https://github.com",
    ] {
        assert!(!assets::release_cdn(&url.parse().unwrap()));
    }
}

fn archive(names: &[&str]) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::fast(),
    ));
    for &name in names {
        let mut h = tar::Header::new_gnu();
        h.set_size(3);
        h.set_mode(0o755);
        h.set_cksum();
        tar.append_data(&mut h, name, &b"bin"[..]).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

#[test]
fn archive_is_exact_and_never_overwrites_a_file() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let name = get_asset_name();
    let bytes = archive(&[name]);
    let files = assets::payload(&bytes, true, None)?;
    assert_eq!(assets::payload(&bytes, true, Some(tmp.path()))?, files);
    assert!(assets::payload(&bytes, true, Some(tmp.path())).is_err());
    assert!(assets::payload(&archive(&[name, name]), true, None).is_err());
    assert!(assets::payload(&archive(&[name, "extra"]), true, None).is_err());
    assert!(assets::payload(&archive(&["folder/jcode"]), true, None).is_err());
    Ok(())
}

#[cfg(unix)]
#[test]
fn edited_payload_wrapper_or_pinned_channel_never_qualifies() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let layout = Layout {
        builds: tmp.path().join("builds"),
        launcher: tmp.path().join("jcode"),
    };
    let tag = "v1.2.3";
    let path = layout.binary(tag);
    let dir = path.parent().unwrap();
    fs::create_dir_all(dir)?;
    let payload = dir.join(format!("{}.bin", get_asset_name()));
    let wrapper = "#!/bin/sh\necho 5\n";
    fs::write(&path, wrapper)?;
    fs::write(&payload, b"official")?;
    crate::platform::set_permissions_executable(&path)?;
    let files = [&path, &payload]
        .into_iter()
        .map(|p| {
            (
                p.file_name().unwrap().to_str().unwrap().to_owned(),
                assets::digest(fs::File::open(p).unwrap(), std::io::sink()).unwrap(),
            )
        })
        .collect();
    let channel = |key: &str| layout.builds.join(key).join(build::binary_name());
    for key in ["stable", "current", "shared-server"] {
        let link = channel(key);
        fs::create_dir_all(link.parent().unwrap())?;
        symlink(&path, link)?;
        fs::write(layout.builds.join(format!("{key}-version")), "1.2.3\n")?;
    }
    symlink(channel("stable"), &layout.launcher)?;
    let running = payload.canonicalize()?;
    let staged = Staged {
        version: tag.into(),
        path: path.clone(),
        files,
        shared: true,
        protocol: 5,
    };
    assert_eq!(
        layout.tracks(tag, Some(&staged.files), Some(&running)),
        Some(true)
    );
    assert!(
        layout
            .tracks(tag, Some(&staged.files), Some(&path))
            .is_none()
    );
    assert_eq!(probe(&path)?, 5);
    assert!(staged.matches(&layout));
    fs::write(&payload, b"modified")?;
    assert!(!staged.matches(&layout));
    fs::write(&payload, b"official")?;
    fs::write(&path, "#!/bin/sh\necho 6\n")?;
    assert!(!staged.matches(&layout));
    fs::write(&path, wrapper)?;
    fs::write(layout.builds.join("shared-server-version"), "pinned")?;
    assert!(!staged.matches(&layout));
    fs::write(layout.builds.join("shared-server-version"), "1.2.3")?;
    fs::write(dir.join("extra"), "local")?;
    assert!(!staged.matches(&layout));
    Ok(())
}

#[test]
fn only_one_update_publisher_at_a_time() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let guard = install_lock(dir.path())?;
    assert!(install_lock(dir.path()).is_err());
    drop(guard);
    assert!(install_lock(dir.path()).is_ok());
    Ok(())
}

#[test]
fn older_official_cache_is_not_a_pin_but_source_custom_and_newer_versions_are() {
    let allowed = |meta: &UpdateMetadata| metadata_allows(meta, "v1.3.0", Stable);
    let mut meta = UpdateMetadata::default();
    assert!(allowed(&meta));
    for (tag, ok) in [
        ("v1.2.0", true),
        ("v1.3.0", true),
        ("v1.4.0", false),
        ("v1.2.0-preview.1", false),
        ("main-local", false),
    ] {
        meta.installed_version = Some(tag.into());
        meta.installed_from = Some(official_source(tag));
        assert_eq!(allowed(&meta), ok, "{tag}");
    }
    meta.installed_version = Some("v1.2.0".into());
    for source in [
        "source",
        "https://example.com/release",
        &official_source("v1.1.0"),
    ] {
        meta.installed_from = Some(source.into());
        assert!(!allowed(&meta));
    }
}

#[cfg(unix)]
#[test]
fn explicit_default_home_only_falls_back_to_missing_standard_launcher() -> Result<()> {
    use jcode_env::EnvVarGuard as Env;
    let _guard = crate::storage::lock_test_env();
    let tmp = tempfile::tempdir()?;
    let home = tmp.path();
    let _user = Env::set("HOME", home);
    let _install = Env::remove("JCODE_INSTALL_DIR");
    let _default = Env::set("JCODE_HOME", home.join(".jcode"));
    let layout = Layout::load()?;
    assert_eq!(layout.launcher, home.join(".local/bin/jcode"));
    assert!(!layout.builds.exists());
    {
        let _private = Env::set("JCODE_HOME", home.join("other"));
        assert_eq!(Layout::load()?.launcher, home.join("other/bin/jcode"));
    }
    {
        let _custom = Env::set("JCODE_INSTALL_DIR", home.join("custom"));
        assert_eq!(Layout::load()?.launcher, home.join("custom/jcode"));
    }
    let pinned = home.join(".jcode/bin/jcode");
    fs::create_dir_all(pinned.parent().unwrap())?;
    std::os::unix::fs::symlink("missing", &pinned)?;
    assert_eq!(Layout::load()?.launcher, pinned);
    Ok(())
}

#[test]
fn windows_copy_install_recognizes_immutable_reexec_but_not_edited_channels() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let layout = Layout {
        builds: tmp.path().join("builds"),
        launcher: tmp.path().join("jcode.exe"),
    };
    let tag = "v1.2.3";
    let binary = layout.binary(tag);
    let digest = assets::digest(&b"official"[..], std::io::sink())?;
    let files = Digests::from([(build::binary_name().to_string(), digest)]);
    let channel = |name: &str| layout.builds.join(name).join(build::binary_name());
    let paths = [
        binary,
        layout.launcher.clone(),
        channel("stable"),
        channel("current"),
    ];
    for path in &paths {
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, b"official")?;
    }
    for name in ["stable", "current"] {
        fs::write(layout.builds.join(format!("{name}-version")), "1.2.3")?;
    }
    let tracks = |running: &Path| layout.tracks_layout(tag, Some(&files), Some(running), true);
    for path in &paths {
        assert_eq!(tracks(&path.canonicalize()?), Some(false));
    }
    let copy = tmp.path().join("other.exe");
    fs::copy(&paths[0], &copy)?;
    assert!(tracks(&copy.canonicalize()?).is_none());
    fs::write(channel("current"), b"edited")?;
    assert!(tracks(&paths[0].canonicalize()?).is_none());
    Ok(())
}
