//! macOS framework calls (CoreFoundation, IOKit, Carbon) behind safe wrappers.

use std::ffi::CString;
use std::os::raw::{c_char, c_void};

type CFStringRef = *const c_void;
type IOPMAssertionID = u32;
type IOReturn = i32;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_IOPM_ASSERTION_LEVEL_ON: u32 = 255;
const K_IO_RETURN_SUCCESS: IOReturn = 0;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> CFStringRef;
    fn CFRelease(cf: *const c_void);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOPMAssertionCreateWithName(
        assertion_type: CFStringRef,
        assertion_level: u32,
        assertion_name: CFStringRef,
        assertion_id: *mut IOPMAssertionID,
    ) -> IOReturn;
    fn IOPMAssertionRelease(assertion_id: IOPMAssertionID) -> IOReturn;
}

/// An owned CFString, released on drop.
struct CfString(CFStringRef);

impl CfString {
    fn new(value: &str) -> Result<Self, i32> {
        let c_string = CString::new(value).map_err(|_| -1)?;
        // SAFETY: c_string is NUL-terminated UTF-8 and outlives the call; a
        // null allocator selects the default allocator.
        let cf = unsafe {
            CFStringCreateWithCString(
                std::ptr::null(),
                c_string.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            )
        };
        (!cf.is_null()).then_some(Self(cf)).ok_or(-1)
    }
}

impl Drop for CfString {
    fn drop(&mut self) {
        // SAFETY: we own one reference from a Create call; released once.
        unsafe { CFRelease(self.0) };
    }
}

/// An IOKit power assertion; released on drop.
#[derive(Debug)]
pub struct IopmAssertion {
    id: IOPMAssertionID,
}

impl IopmAssertion {
    /// Create an assertion of `assertion_type` (e.g.
    /// `"PreventUserIdleSystemSleep"`) named `reason`. Errors carry the raw
    /// IOReturn, or -1 if a string could not be converted.
    pub fn create(assertion_type: &str, reason: &str) -> Result<Self, i32> {
        let kind = CfString::new(assertion_type)?;
        let name = CfString::new(reason)?;
        let mut id = 0;
        // SAFETY: both CFStrings are alive for the call; id is a valid out pointer.
        let result = unsafe {
            IOPMAssertionCreateWithName(kind.0, K_IOPM_ASSERTION_LEVEL_ON, name.0, &mut id)
        };
        if result == K_IO_RETURN_SUCCESS {
            Ok(Self { id })
        } else {
            Err(result)
        }
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// Release now, reporting the IOReturn on failure.
    pub fn release(self) -> Result<(), i32> {
        let id = self.id;
        std::mem::forget(self);
        release_assertion(id)
    }
}

fn release_assertion(id: IOPMAssertionID) -> Result<(), i32> {
    // SAFETY: integer argument only; id came from a successful create.
    let result = unsafe { IOPMAssertionRelease(id) };
    if result == K_IO_RETURN_SUCCESS {
        Ok(())
    } else {
        Err(result)
    }
}

impl Drop for IopmAssertion {
    fn drop(&mut self) {
        // Drop cannot return an IOReturn. Call release() to observe it.
        if let Err(code) = release_assertion(self.id) {
            eprintln!("Unable to release power assertion: {code}");
        }
    }
}

#[repr(C)]
struct ProcessSerialNumber {
    high: u32,
    low: u32,
}

// `kCurrentProcess` from MacTypes / Process Manager.
const K_CURRENT_PROCESS: u32 = 2;
// `kProcessTransformToUIElementApplication` from ApplicationServices.
const K_PROCESS_TRANSFORM_TO_UI_ELEMENT_APPLICATION: u32 = 4;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn TransformProcessType(psn: *const ProcessSerialNumber, transform_state: u32) -> i32;
}

#[link(name = "Carbon", kind = "framework")]
unsafe extern "C" {
    fn RunApplicationEventLoop();
}

/// Promote this process to a UIElement application (window-server connection,
/// no Dock icon). Returns the raw OSStatus (0 == `noErr`).
pub fn promote_to_ui_element() -> i32 {
    let psn = ProcessSerialNumber {
        high: 0,
        low: K_CURRENT_PROCESS,
    };
    // SAFETY: psn is a valid ProcessSerialNumber for the call; the transform
    // constant is a documented Process Manager value.
    unsafe { TransformProcessType(&psn, K_PROCESS_TRANSFORM_TO_UI_ELEMENT_APPLICATION) }
}

/// Run the Carbon application event loop on the calling (main) thread.
pub fn run_application_event_loop() {
    // SAFETY: takes no arguments; services the calling thread's event loop.
    unsafe { RunApplicationEventLoop() };
}
