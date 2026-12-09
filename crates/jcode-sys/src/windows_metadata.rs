//! File metadata operations with bounded self-relative descriptor validation.
use std::{ffi::c_void, fs::File, io, os::windows::io::AsRawHandle, path::Path};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetFileSecurityW, OWNER_SECURITY_INFORMATION, SetFileSecurityW,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};

const FILE_SECURITY: u32 = OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION;

fn validated_descriptor(bytes: &[u8]) -> io::Result<Vec<u32>> {
    if bytes.len() < 20 || bytes[0] != 1 || bytes[3] & 0x80 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid self-relative security descriptor header",
        ));
    }
    let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    let mut aligned = vec![0u32; bytes.len().div_ceil(4)];
    for (word, chunk) in aligned.iter_mut().zip(bytes.chunks(4)) {
        let mut raw = [0; 4];
        raw[..chunk.len()].copy_from_slice(chunk);
        *word = u32::from_ne_bytes(raw);
    }
    // SAFETY: this terminated constant names the already-loaded user-mode runtime.
    let module = unsafe { GetModuleHandleW(windows_sys::w!("ntdll.dll")) };
    if module.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: module is a live borrowed module, and the export name is terminated.
    let address = unsafe {
        GetProcAddress(
            module,
            c"RtlValidRelativeSecurityDescriptor".as_ptr().cast(),
        )
    }
    .ok_or_else(io::Error::last_os_error)?;
    // SAFETY: the named ntdll export uses the documented BOOLEAN/system ABI:
    // (PSECURITY_DESCRIPTOR, ULONG length, SECURITY_INFORMATION). No kernel import is linked.
    let validate: unsafe extern "system" fn(*const c_void, u32, u32) -> u8 =
        unsafe { std::mem::transmute(address) };
    // SAFETY: the header was checked before any native read; the owned u32 buffer
    // is aligned, holds len initialized bytes, and this API bounds all offsets by len.
    if unsafe { validate(aligned.as_ptr().cast(), len, FILE_SECURITY) } == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid bounded security descriptor",
        ));
    }
    Ok(aligned)
}

pub fn read_file_security_descriptor(path: &Path) -> io::Result<Vec<u8>> {
    let wide = super::wide_null(path);
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in file path",
        ));
    }
    let mut needed = 0;
    // SAFETY: terminated path, a null zero-capacity buffer, and a live length output.
    unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            FILE_SECURITY,
            std::ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }
    let capacity = needed;
    let mut words = vec![0u32; (capacity as usize).div_ceil(4)];
    // SAFETY: aligned output storage is at least capacity bytes and lives through the call.
    if unsafe {
        GetFileSecurityW(
            wide.as_ptr(),
            FILE_SECURITY,
            words.as_mut_ptr().cast(),
            capacity,
            &mut needed,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if needed > capacity {
        return Err(io::Error::other("Security descriptor grew during capture"));
    }
    let bytes: Vec<u8> = words
        .into_iter()
        .flat_map(u32::to_ne_bytes)
        .take(needed as usize)
        .collect();
    validated_descriptor(&bytes)?;
    Ok(bytes)
}

pub fn write_file_security_descriptor(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut descriptor = validated_descriptor(bytes)?;
    let wide = super::wide_null(path);
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "NUL in file path",
        ));
    }
    // SAFETY: the owned aligned descriptor passed length-bounded native validation;
    // it and the terminated path stay alive throughout this read-only descriptor use.
    if unsafe { SetFileSecurityW(wide.as_ptr(), FILE_SECURITY, descriptor.as_mut_ptr().cast()) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn file_link_count(file: &File) -> io::Result<u32> {
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
    // SAFETY: a live borrowed file handle and an output for one full structure.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: success initializes the entire structure.
    Ok(unsafe { info.assume_init() }.nNumberOfLinks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_and_truncated_descriptors_are_rejected_before_application() {
        let mut valid = vec![0; 40];
        valid[0] = 1;
        valid[2] = 4;
        valid[3] = 0x80;
        valid[4] = 28;
        valid[16] = 20;
        valid[20] = 2;
        valid[22] = 8;
        valid[28] = 1;
        valid[29] = 1;
        valid[35] = 5;
        valid[36] = 18;
        validated_descriptor(&valid).unwrap();
        let mut null_dacl = valid.clone();
        null_dacl[16..20].fill(0);
        validated_descriptor(&null_dacl).unwrap();
        for len in 0..valid.len() {
            assert!(
                validated_descriptor(&valid[..len]).is_err(),
                "truncated at {len}"
            );
        }
        for (start, data) in [
            (0, vec![2]),
            (3, vec![0]),
            (4, vec![0; 4]),
            (4, vec![255; 4]),
            (16, vec![255; 4]),
            (22, vec![255; 2]),
            (24, vec![1]),
            (28, vec![2]),
            (29, vec![255]),
        ] {
            let mut malformed = valid.clone();
            malformed[start..start + data.len()].copy_from_slice(&data);
            assert!(
                validated_descriptor(&malformed).is_err(),
                "malformed at {start}"
            );
        }
    }

    #[test]
    fn captured_protected_dacl_roundtrips_and_invalid_bytes_preserve_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("private");
        std::fs::write(&path, b"retained").unwrap();
        super::super::set_owner_only_acl(&path, 0).unwrap();
        let original = read_file_security_descriptor(&path).unwrap();
        let nul_path = std::path::PathBuf::from(format!("{}\0suffix", path.display()));
        assert_eq!(
            write_file_security_descriptor(&nul_path, &original)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        for malformed in [&[][..], &original[..19]] {
            assert!(write_file_security_descriptor(&path, malformed).is_err());
            assert_eq!(read_file_security_descriptor(&path).unwrap(), original);
            assert_eq!(std::fs::read(&path).unwrap(), b"retained");
        }
        write_file_security_descriptor(&path, &original).unwrap();
        assert_eq!(read_file_security_descriptor(&path).unwrap(), original);
        assert_eq!(file_link_count(&File::open(&path).unwrap()).unwrap(), 1);
    }
}
