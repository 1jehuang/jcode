//! Terminate the owned SSH client and its dedicated process group on drop.

use tokio::process::Child;

pub(super) struct OwnedChild(pub(super) Child);
impl OwnedChild {
    pub(super) fn kill(&mut self) {
        if let Some(pid) = self.0.id() {
            // Only the dedicated group we created, including ProxyCommand helpers.
            if let Err(error) = jcode_sys::kill(-(pid as i32), libc::SIGKILL)
                && error.raw_os_error() != Some(libc::ESRCH)
            {
                crate::logging::warn(&format!(
                    "Failed to stop SSH transport process group: {error}"
                ));
            }
            if let Err(error) = self.0.start_kill()
                && error.kind() != std::io::ErrorKind::InvalidInput
                && error.raw_os_error() != Some(libc::ESRCH)
            {
                crate::logging::debug(&format!("Failed to terminate SSH client: {error}"));
            }
        }
    }
}
impl Drop for OwnedChild {
    fn drop(&mut self) {
        self.kill();
    }
}
