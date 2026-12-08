//! Bounded, no-follow extended attribute operations.
use std::{ffi::CStr, io};

pub fn list_xattrs_nofollow(path: &CStr, buffer: &mut [u8]) -> io::Result<usize> {
    // A null zero-capacity buffer requests the size on both platforms.
    let output = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    // SAFETY: path is terminated and the output pointer has buffer.len() writable bytes.
    let size = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::llistxattr(path.as_ptr(), output, buffer.len())
        }
        #[cfg(target_os = "macos")]
        {
            libc::listxattr(path.as_ptr(), output, buffer.len(), libc::XATTR_NOFOLLOW)
        }
    };
    if size < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(size as usize)
    }
}

pub fn get_xattr_nofollow(path: &CStr, name: &CStr, buffer: &mut [u8]) -> io::Result<usize> {
    let output = if buffer.is_empty() {
        std::ptr::null_mut()
    } else {
        buffer.as_mut_ptr().cast()
    };
    // SAFETY: both strings are terminated; output capacity is passed with its live pointer.
    let size = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::lgetxattr(path.as_ptr(), name.as_ptr(), output, buffer.len())
        }
        #[cfg(target_os = "macos")]
        {
            libc::getxattr(
                path.as_ptr(),
                name.as_ptr(),
                output,
                buffer.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        }
    };
    if size < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(size as usize)
    }
}

pub fn set_xattr_nofollow(path: &CStr, name: &CStr, value: &[u8]) -> io::Result<()> {
    // SAFETY: terminated strings and a live value slice with its exact byte length.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::lsetxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        }
        #[cfg(target_os = "macos")]
        {
            libc::setxattr(
                path.as_ptr(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
                libc::XATTR_NOFOLLOW,
            )
        }
    };
    if result != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

pub fn remove_xattr_nofollow(path: &CStr, name: &CStr) -> io::Result<()> {
    // SAFETY: both strings are terminated and outlive the call.
    let result = unsafe {
        #[cfg(target_os = "linux")]
        {
            libc::lremovexattr(path.as_ptr(), name.as_ptr())
        }
        #[cfg(target_os = "macos")]
        {
            libc::removexattr(path.as_ptr(), name.as_ptr(), libc::XATTR_NOFOLLOW)
        }
    };
    if result != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}
