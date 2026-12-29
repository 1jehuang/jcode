//! One private Job Object per negotiated shell call. Enroll the suspended
//! shell before it can create any descendants. Dropping the RPC drops the
//! sole non-inheritable job handle and stops the entire still-owned job.
use std::io;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};
use std::ptr::{null, null_mut};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Threading::CREATE_SUSPENDED;

/// Stable access to the primary thread handle is required. On older Rust
/// builds continue to use the existing legacy worker protocol instead.
pub const SUPPORTED: bool = rustversion::cfg!(since(1.100));

pub struct CommandJob(OwnedHandle);

impl CommandJob {
    /// Build a private process group before spawning. The child is returned
    /// running only after the kernel has acknowledged its membership.
    pub fn spawn(mut command: Command) -> io::Result<(Self, Child)> {
        if !SUPPORTED {
            return Err(io::ErrorKind::Unsupported.into());
        }
        // SAFETY: null attributes create a non-inheritable handle. A null
        // name creates a new job, never an alias of another process's job.
        let raw = unsafe { CreateJobObjectW(null(), null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the successful call transferred one owned kernel handle.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
        job.set_kill_on_close(true)?;
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        // SAFETY: both handles remain open for the duration of the call.
        // This process was created suspended by this invocation only.
        if unsafe { AssignProcessToJobObject(raw, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            // A restrictive parent job can forbid nested assignment. The
            // command hasn't run. Never resume it outside our ownership.
            if child.kill().is_ok() {
                child.wait()?;
            }
            return Err(error);
        }
        resume(&child)?;
        Ok((job, child))
    }

    fn set_kill_on_close(&self, enabled: bool) -> io::Result<()> {
        // SAFETY: this Win32 POD contains only integers and counters. Zero
        // selects no limits and leaves unused fields initialized.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        if enabled {
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        }
        // SAFETY: valid job and initialized structure matching the class and size.
        let ok = unsafe {
            SetInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Normal completion should not kill deliberately detached work whose
    /// stdio is independent of the shell (the same policy as on Unix).
    pub fn disarm(self) -> io::Result<()> {
        self.set_kill_on_close(false)
    }

    /// Termination is a request, not proof. Confirm the job is empty too.
    pub fn terminate(&self) -> io::Result<()> {
        // SAFETY: we own this handle and never look up a process by PID.
        if unsafe { TerminateJobObject(self.0.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn is_empty(&self) -> io::Result<bool> {
        // SAFETY: all fields are integers, and read only after a successful query.
        let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
        // SAFETY: output buffer size matches the requested accounting class,
        // and the handle and output buffer live for the duration of the query.
        let ok = unsafe {
            QueryInformationJobObject(
                self.0.as_raw_handle(),
                JobObjectBasicAccountingInformation,
                (&raw mut info).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.ActiveProcesses == 0)
    }
}

#[rustversion::since(1.100)]
fn resume(child: &Child) -> io::Result<()> {
    use std::os::windows::process::ChildExt;
    use windows_sys::Win32::System::Threading::ResumeThread;
    // SAFETY: borrowed primary thread handle of our own suspended Child;
    // child is alive and already enrolled in the kill-on-close job.
    let count = unsafe { ResumeThread(child.main_thread_handle().as_raw_handle()) };
    match count {
        1 => Ok(()),
        u32::MAX => Err(io::Error::last_os_error()),
        _ => Err(io::Error::other("Unexpected shell suspension state")),
    }
}

#[rustversion::before(1.100)]
fn resume(_: &Child) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}
