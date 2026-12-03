//! The only file in this crate that may contain `unsafe`. `GlobalAlloc` is an `unsafe trait`; every
//! method forwards to [`System`] unchanged and only bumps atomic counters around the call.

#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// A snapshot of the counters since the last [`Counting::reset`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
    /// The largest size requested by any single `alloc`, `alloc_zeroed` or `realloc` call.
    pub max_single: u64,
    /// The most bytes live at once, as growth over the bytes live at the reset.
    pub peak_live: u64,
    /// The number of allocation calls.
    pub calls: u64,
}

/// Wraps the system allocator and records the largest single request and the live-byte peak.
#[derive(Debug)]
pub struct Counting {
    max_single: AtomicU64,
    live: AtomicU64,
    peak: AtomicU64,
    calls: AtomicU64,
    base: AtomicU64,
}

impl Counting {
    /// An allocator with zeroed counters, usable in a `static`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            max_single: AtomicU64::new(0),
            live: AtomicU64::new(0),
            peak: AtomicU64::new(0),
            calls: AtomicU64::new(0),
            base: AtomicU64::new(0),
        }
    }

    /// Start a new measurement: the peak restarts at what is live now, the rest at zero.
    pub fn reset(&self) {
        let live = self.live.load(Relaxed);
        self.base.store(live, Relaxed);
        self.peak.store(live, Relaxed);
        self.max_single.store(0, Relaxed);
        self.calls.store(0, Relaxed);
    }

    /// The counters since the last reset.
    #[must_use]
    pub fn stats(&self) -> Stats {
        Stats {
            max_single: self.max_single.load(Relaxed),
            peak_live: self
                .peak
                .load(Relaxed)
                .saturating_sub(self.base.load(Relaxed)),
            calls: self.calls.load(Relaxed),
        }
    }

    fn grow(&self, request: u64, added: u64) {
        self.calls.fetch_add(1, Relaxed);
        self.max_single.fetch_max(request, Relaxed);
        let now = self.live.fetch_add(added, Relaxed) + added;
        self.peak.fetch_max(now, Relaxed);
    }
}

impl Default for Counting {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: every method forwards its arguments to `System`, which upholds the `GlobalAlloc`
// contract, and returns its result unchanged; the counters are atomics and never touch the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc` is passed through to `System::alloc` as is.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            self.grow(layout.size() as u64, layout.size() as u64);
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract for `alloc_zeroed` is passed through unchanged.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            self.grow(layout.size() as u64, layout.size() as u64);
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` and `layout` are the pair the caller got from this allocator, which got
        // them from `System`.
        unsafe { System.dealloc(ptr, layout) };
        self.live.fetch_sub(layout.size() as u64, Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `ptr`, `layout` and `new_size` satisfy `realloc`'s contract as the caller's did.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            let old = layout.size() as u64;
            let new = new_size as u64;
            if new >= old {
                self.grow(new, new - old);
            } else {
                self.live.fetch_sub(old - new, Relaxed);
            }
        }
        p
    }
}
