//! One shared counting global allocator for jcode allocation tests, benches and
//! probes.
//!
//! Install it with
//!
//! ```ignore
//! #[global_allocator]
//! static ALLOCATOR: jcode_alloc_counter::CountingAllocator = jcode_alloc_counter::CountingAllocator;
//! ```
//!
//! then measure with either:
//!
//! * [`count_thread`]: counts only allocations made by the current thread while
//!   the closure runs. Safe under the parallel test harness.
//! * [`start_global`] / [`stop_global`]: counts allocations from every thread
//!   between the two calls, for single-threaded probes and benches.
//!
//! Every `alloc`, `alloc_zeroed` and `realloc` request counts as one call and
//! adds its requested size (the new size for `realloc`) to `bytes`. This counts
//! requests, not RSS or live memory. `dealloc` is never counted, except for the
//! logical live/peak tracking in [`stop_global_detailed`].
#![deny(unsafe_op_in_unsafe_fn, clippy::undocumented_unsafe_blocks)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering::Relaxed};

/// Allocation requests and requested bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Number of `alloc`, `alloc_zeroed` and `realloc` requests.
    pub calls: u64,
    /// Sum of requested sizes (new size for `realloc`).
    pub bytes: u64,
}

/// Global counts plus logical live-byte tracking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalCounts {
    pub counts: Counts,
    /// Bytes allocated minus bytes freed while counting. May be negative when
    /// memory allocated before [`start_global`] is freed during counting.
    pub live: i64,
    /// Maximum of `live` observed while counting.
    pub peak: i64,
}

/// A [`System`]-backed allocator that records allocation requests.
pub struct CountingAllocator;

thread_local! {
    // `const` init with a `Copy` type: no lazy init and no TLS destructor, so
    // the allocator can touch it at any point of a thread's life.
    static THREAD: Cell<(bool, Counts)> = const { Cell::new((false, Counts { calls: 0, bytes: 0 })) };
}

static GLOBAL_ON: AtomicBool = AtomicBool::new(false);
static CALLS: AtomicU64 = AtomicU64::new(0);
static BYTES: AtomicU64 = AtomicU64::new(0);
static LIVE: AtomicI64 = AtomicI64::new(0);
static PEAK: AtomicI64 = AtomicI64::new(0);

#[inline]
fn record(size: usize, freed: usize) {
    // `try_with` because the allocator may run during TLS teardown.
    if let Ok((true, c)) = THREAD.try_with(Cell::get) {
        THREAD.with(|cell| {
            cell.set((
                true,
                Counts {
                    calls: c.calls + 1,
                    bytes: c.bytes + size as u64,
                },
            ))
        });
    }
    if GLOBAL_ON.load(Relaxed) {
        CALLS.fetch_add(1, Relaxed);
        BYTES.fetch_add(size as u64, Relaxed);
        let delta = size as i64 - freed as i64;
        let live = LIVE.fetch_add(delta, Relaxed) + delta;
        PEAK.fetch_max(live, Relaxed);
    }
}

// SAFETY: every method forwards to `System` with the caller's arguments
// unchanged, so `System` upholds the `GlobalAlloc` contract. The bookkeeping
// only touches atomics and a const thread-local `Cell`, never allocates, and
// cannot unwind.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc`'s contract for `layout`.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            record(layout.size(), 0);
        }
        ptr
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `GlobalAlloc::alloc_zeroed`'s contract.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            record(layout.size(), 0);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if GLOBAL_ON.load(Relaxed) {
            LIVE.fetch_sub(layout.size() as i64, Relaxed);
        }
        // SAFETY: `ptr` was allocated by this allocator, i.e. by `System`,
        // with `layout`, as the caller guarantees.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr`/`layout` came from `System` via this allocator and the
        // caller upholds `GlobalAlloc::realloc`'s contract for `new_size`.
        let next = unsafe { System.realloc(ptr, layout, new_size) };
        if !next.is_null() {
            record(new_size, layout.size());
        }
        next
    }
}

/// Runs `f` and returns the allocations the current thread made during it.
///
/// Nested calls are supported: the inner call's allocations are also added to
/// the outer measurement.
pub fn count_thread<R>(f: impl FnOnce() -> R) -> (R, Counts) {
    struct Restore((bool, Counts));
    impl Drop for Restore {
        fn drop(&mut self) {
            let (active, mut outer) = self.0;
            THREAD.with(|cell| {
                if active {
                    let (_, inner) = cell.get();
                    outer.calls += inner.calls;
                    outer.bytes += inner.bytes;
                }
                cell.set((active, outer));
            });
        }
    }
    let restore = Restore(THREAD.with(|cell| cell.replace((true, Counts::default()))));
    let result = f();
    let (_, counts) = THREAD.with(Cell::get);
    drop(restore);
    (result, counts)
}

/// Resets the global counters and starts counting allocations on all threads.
pub fn start_global() {
    CALLS.store(0, Relaxed);
    BYTES.store(0, Relaxed);
    LIVE.store(0, Relaxed);
    PEAK.store(0, Relaxed);
    GLOBAL_ON.store(true, Relaxed);
}

/// Stops global counting and returns the counts since [`start_global`].
pub fn stop_global() -> Counts {
    stop_global_detailed().counts
}

/// Like [`stop_global`], also returning logical live and peak bytes.
pub fn stop_global_detailed() -> GlobalCounts {
    GLOBAL_ON.store(false, Relaxed);
    GlobalCounts {
        counts: Counts {
            calls: CALLS.load(Relaxed),
            bytes: BYTES.load(Relaxed),
        },
        live: LIVE.load(Relaxed),
        peak: PEAK.load(Relaxed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;

    // Global counting is process-wide; serialize tests that use it.
    static GLOBAL_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn counts_alloc_and_realloc_on_thread() {
        let (v, counts) = count_thread(|| {
            let mut v: Vec<u8> = Vec::with_capacity(8);
            v.reserve_exact(24);
            std::hint::black_box(v)
        });
        assert_eq!(v.capacity(), 24);
        assert_eq!(
            counts,
            Counts {
                calls: 2,
                bytes: 8 + 24
            }
        );
    }

    #[test]
    fn counts_alloc_zeroed() {
        let (_v, counts) = count_thread(|| std::hint::black_box(vec![0u8; 64]));
        assert_eq!(
            counts,
            Counts {
                calls: 1,
                bytes: 64
            }
        );
    }

    #[test]
    fn dealloc_and_no_alloc_are_free() {
        let b = Box::new(5u64);
        let ((), counts) = count_thread(|| drop(std::hint::black_box(b)));
        assert_eq!(counts, Counts::default());
    }

    #[test]
    fn nested_counts_roll_up() {
        let ((_a, (_b, inner)), outer) = count_thread(|| {
            let a = Box::new([0u8; 16]);
            (a, count_thread(|| Box::new([0u8; 4])))
        });
        assert_eq!(inner, Counts { calls: 1, bytes: 4 });
        assert_eq!(
            outer,
            Counts {
                calls: 2,
                bytes: 20
            }
        );
    }

    #[test]
    fn nested_unwind_restores_outer_measurement() {
        let payload = Box::new(());
        let ((), outer) = count_thread(|| {
            drop(std::hint::black_box(Box::new([0u8; 16])));
            let result = std::panic::catch_unwind(|| {
                count_thread(|| {
                    drop(std::hint::black_box(Box::new([0u8; 4])));
                    std::panic::resume_unwind(payload);
                });
            });
            assert!(result.is_err());
            drop(std::hint::black_box(Box::new([0u8; 8])));
        });
        // The unwinder may allocate as well.
        assert!(outer.calls >= 3 && outer.bytes >= 28);
        assert_eq!(THREAD.with(Cell::get), (false, Counts::default()));
    }

    #[test]
    fn global_counts_other_threads() {
        let _g = GLOBAL_LOCK.lock().unwrap();
        start_global();
        std::thread::scope(|s| {
            s.spawn(|| drop(std::hint::black_box(Box::new([0u8; 100]))));
        });
        let c = stop_global_detailed();
        assert!(c.counts.calls >= 1);
        assert!(c.counts.bytes >= 100);
        assert!(c.peak >= c.live);
    }

    #[test]
    fn global_live_and_peak() {
        let _g = GLOBAL_LOCK.lock().unwrap();
        start_global();
        let a = std::hint::black_box(Box::new([0u8; 1000]));
        drop(a);
        let c = stop_global_detailed();
        // Other test threads may allocate and free concurrently, so live and
        // peak are only loosely bounded here.
        assert!(c.counts.bytes >= 1000);
        assert!(c.peak >= c.live);
        let before = stop_global();
        let _b = std::hint::black_box(Box::new(1u8));
        assert_eq!(stop_global(), before, "counting stopped");
    }
}
