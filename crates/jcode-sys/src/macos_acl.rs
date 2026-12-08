use std::{io, path::Path};

// macOS ACL access via acl(3). `libc` does not expose these, so declare them.
const ACL_TYPE_EXTENDED: u32 = 0x0000_0100;

unsafe extern "C" {
    fn acl_get_file(path: *const libc::c_char, acl_type: u32) -> *mut libc::c_void;
    fn acl_set_file(
        path: *const libc::c_char,
        acl_type: u32,
        acl: *mut libc::c_void,
    ) -> libc::c_int;
    fn acl_to_text(acl: *mut libc::c_void, len: *mut isize) -> *mut libc::c_char;
    fn acl_from_text(text: *const libc::c_char) -> *mut libc::c_void;
    fn acl_init(count: libc::c_int) -> *mut libc::c_void;
    fn acl_free(obj: *mut libc::c_void) -> libc::c_int;
}

/// Read a macOS extended ACL as its text form. Empty means no extended ACL
/// when the OS reports no ACL. Other capture errors must retain the original.
pub fn read_acl(path: &Path) -> io::Result<Vec<u8>> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    // SAFETY: c_path is terminated and ACL_TYPE_EXTENDED is the platform constant.
    let acl = unsafe { acl_get_file(c_path.as_ptr(), ACL_TYPE_EXTENDED) };
    if acl.is_null() {
        let error = std::io::Error::last_os_error();
        return if matches!(error.raw_os_error(), Some(libc::ENOENT | libc::ENOATTR)) {
            Ok(Vec::new())
        } else {
            Err(error)
        };
    }
    let mut len: isize = 0;
    // SAFETY: acl is a live OS-owned ACL; len is a writable size output.
    let text = unsafe { acl_to_text(acl, &mut len) };
    let result = if text.is_null() {
        Err(std::io::Error::last_os_error())
    } else {
        // SAFETY: acl_to_text returned this buffer and its length, live until acl_free.
        let bytes =
            unsafe { std::slice::from_raw_parts(text.cast::<u8>(), len.max(0) as usize) }.to_vec();
        // SAFETY: acl_to_text allocated text, freed exactly once.
        unsafe { acl_free(text.cast::<libc::c_void>()) };
        Ok(bytes)
    };
    // SAFETY: this ACL was allocated above and is freed exactly once.
    unsafe { acl_free(acl) };
    result
}

/// Restore a captured macOS ACL onto the staged file before it replaces the
/// original. An empty capture means the original had none, so clear any ACL
/// the sibling inherited rather than let the replacement widen access.
pub fn write_acl(path: &Path, acl_text: &[u8]) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).map_err(io::Error::other)?;
    if acl_text.is_empty() {
        // SAFETY: acl_init takes an integer and returns a checked owned ACL.
        let empty = unsafe { acl_init(0) };
        if empty.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: path is terminated and empty is a live ACL.
        // SAFETY: path is terminated and acl is a live, successfully parsed ACL.
        let rc = unsafe { acl_set_file(c_path.as_ptr(), ACL_TYPE_EXTENDED, empty) };
        // SAFETY: empty was allocated by acl_init and is freed exactly once.
        unsafe { acl_free(empty) };
        // Clearing an ACL that is already absent reports ENOENT; that is fine.
        if rc != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ENOENT) {
                return Err(error);
            }
        }
        return Ok(());
    }
    let c_text = std::ffi::CString::new(acl_text).map_err(io::Error::other)?;
    // SAFETY: acl_from_text parses a terminated byte string and returns an owned ACL.
    let acl = unsafe { acl_from_text(c_text.as_ptr()) };
    if acl.is_null() {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: path is terminated and acl is a live, successfully parsed ACL.
    let rc = unsafe { acl_set_file(c_path.as_ptr(), ACL_TYPE_EXTENDED, acl) };
    // SAFETY: this ACL was allocated above and is freed exactly once.
    unsafe { acl_free(acl) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
