//! Per-thread net heap counter used to attribute RAM to serverless sessions.
//!
//! Install [`CountingAlloc`] as the global allocator to enable it. Without it,
//! [`thread_net_bytes`] returns `None` and per-session RAM stays unknown.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};

static INSTALLED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static NET: Cell<i64> = const { Cell::new(0) };
}

#[inline]
fn bump(delta: i64) {
    let _ = NET.try_with(|n| n.set(n.get().wrapping_add(delta)));
}

/// System allocator wrapper that tracks allocated minus freed bytes per thread.
pub struct CountingAlloc;

// SAFETY: GlobalAlloc only requires that we forward to the system allocator
// with the same layouts we were given, which is exactly what each method here
// does before bumping the thread-local counter.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: layout comes straight from the caller, unmodified.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            bump(layout.size() as i64);
        }
        p
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: layout comes straight from the caller, unmodified.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            bump(layout.size() as i64);
        }
        p
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: ptr was produced by System with this layout.
        unsafe { System.dealloc(ptr, layout) };
        bump(-(layout.size() as i64));
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: ptr was produced by System with this layout; new_size is the
        // caller's requested size, forwarded unmodified.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            bump(new_size as i64 - layout.size() as i64);
        }
        p
    }
}

/// Call once at startup after installing [`CountingAlloc`].
pub fn mark_installed() {
    INSTALLED.store(true, Ordering::Relaxed);
}

/// Net heap bytes allocated by the current thread, if metering is installed.
pub fn thread_net_bytes() -> Option<i64> {
    INSTALLED
        .load(Ordering::Relaxed)
        .then(|| NET.try_with(Cell::get).unwrap_or(0))
}
