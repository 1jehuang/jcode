//! Platform access metadata captured before staging private contents.
use super::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn read_xattrs(path: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let observe_names = |buffer: &mut [u8]| -> Result<Option<usize>> {
        match jcode_sys::list_xattrs_nofollow(&path, buffer) {
            Ok(size) => Ok(Some(size)),
            #[cfg(target_os = "linux")]
            Err(error) if xattrs_unsupported(&error) => Ok(None),
            Err(error) => Err(error).context("Could not list file extended attributes"),
        }
    };
    let Some(size) = observe_names(&mut [])? else {
        return Ok(BTreeMap::new());
    };
    let mut names = vec![0u8; size];
    let Some(got) = observe_names(&mut names)? else {
        return Ok(BTreeMap::new());
    };
    ensure!(
        got <= names.len(),
        "File extended attributes changed during capture"
    );
    names.truncate(got);
    let mut attrs = BTreeMap::new();
    for name in names
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
    {
        // macOS creates provenance on new inodes; it is not restorable user metadata.
        #[cfg(target_os = "macos")]
        if name == b"com.apple.provenance" {
            continue;
        }
        let key = std::ffi::CString::new(name)?;
        let size = jcode_sys::get_xattr_nofollow(&path, &key, &mut [])
            .context("Could not read extended attribute size")?;
        let mut value = vec![0u8; size];
        let got = jcode_sys::get_xattr_nofollow(&path, &key, &mut value)
            .context("Could not read extended attribute")?;
        ensure!(
            got <= value.len(),
            "File extended attribute changed during capture"
        );
        value.truncate(got);
        attrs.insert(String::from_utf8(name.to_vec())?, value);
    }
    Ok(attrs)
}

#[cfg(target_os = "linux")]
pub(super) fn xattrs_unsupported(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(libc::ENOTSUP)
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(super) fn read_xattrs(_path: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    Ok(BTreeMap::new())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn write_xattrs(path: &Path, attrs: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path_c = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    // Linux staged inodes can inherit a parent ACL or security label.
    #[cfg(target_os = "linux")]
    for name in read_xattrs(path)?
        .keys()
        .filter(|name| !attrs.contains_key(*name))
    {
        let name = std::ffi::CString::new(name.as_bytes())?;
        jcode_sys::remove_xattr_nofollow(&path_c, &name)
            .context("Could not remove inherited extended attribute")?;
    }
    for (name, value) in attrs {
        #[cfg(target_os = "macos")]
        if name == "com.apple.provenance" {
            continue;
        }
        let name = std::ffi::CString::new(name.as_bytes())?;
        jcode_sys::set_xattr_nofollow(&path_c, &name, value)
            .context("Could not restore extended attribute")?;
    }
    Ok(())
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub(super) fn write_xattrs(_path: &Path, _attrs: &BTreeMap<String, Vec<u8>>) -> Result<()> {
    Ok(())
}

#[cfg(target_os = "macos")]
pub(super) fn read_acl(path: &Path) -> Result<Vec<u8>> {
    jcode_sys::read_acl(path).context("Could not capture file ACL")
}

#[cfg(target_os = "macos")]
pub(super) fn write_acl(path: &Path, text: &[u8]) -> Result<()> {
    jcode_sys::write_acl(path, text).context("Could not restore file ACL")
}

#[cfg(windows)]
pub(super) fn read_security_descriptor(path: &Path) -> Result<Vec<u8>> {
    jcode_sys::windows::metadata::read_file_security_descriptor(path)
        .context("Could not capture file DACL")
}

#[cfg(windows)]
pub(super) fn write_security_descriptor(path: &Path, bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    jcode_sys::windows::metadata::write_file_security_descriptor(path, bytes)
        .context("Could not restore Windows security descriptor")
}
