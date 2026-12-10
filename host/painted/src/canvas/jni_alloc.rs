//! Android Canvas JNI allocator (`mimalloc` vs system allocator) and purge helper.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, Ordering};

/// An app's allocator: mimalloc (2.x), which spends less per call than
/// Android's scudo (half of a cold boot's CPU, LLP 1076: heavy's cold start
/// 98 -> 69 ms on a Pixel 10 Pro XL); the reader sets
/// `MIMALLOC_PURGE_DELAY=0` before the library loads (mimalloc reads its
/// options from a constructor as it loads), so freed memory goes back at once
/// (decoded pictures otherwise stay held, ~110 MB more on heavy); the system's with
/// `EXACT_MALLOC=system`, to compare. Chosen once, at the first allocation, so
/// every block is freed by the allocator that made it. (mimalloc 3.x crashed
/// in a new thread's first allocation; 2.x ran clean.)
pub struct Allocator;

static CHOSEN: AtomicU8 = AtomicU8::new(0);

fn mimalloc_chosen() -> bool {
    match CHOSEN.load(Ordering::Relaxed) {
        1 => true,
        2 => false,
        _ => {
            // getenv does not allocate.
            let chosen_name = unsafe { libc_getenv(c"EXACT_MALLOC".as_ptr()) };
            let use_system = !chosen_name.is_null()
                && unsafe { std::ffi::CStr::from_ptr(chosen_name) }.to_bytes() == b"system";
            let chosen = if use_system { 2 } else { 1 };
            // Two threads' first allocations agree on one choice.
            match CHOSEN.compare_exchange(0, chosen, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => chosen == 1,
                Err(other) => other == 1,
            }
        }
    }
}

extern "C" {
    #[link_name = "getenv"]
    fn libc_getenv(name: *const std::ffi::c_char) -> *const std::ffi::c_char;
}

// SAFETY: each call goes to the one allocator chosen for the process.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if mimalloc_chosen() {
            mimalloc::MiMalloc.alloc(layout)
        } else {
            System.alloc(layout)
        }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if mimalloc_chosen() {
            mimalloc::MiMalloc.alloc_zeroed(layout)
        } else {
            System.alloc_zeroed(layout)
        }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if mimalloc_chosen() {
            mimalloc::MiMalloc.dealloc(ptr, layout)
        } else {
            System.dealloc(ptr, layout)
        }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if mimalloc_chosen() {
            mimalloc::MiMalloc.realloc(ptr, layout, new_size)
        } else {
            System.realloc(ptr, layout, new_size)
        }
    }
}

/// The system allocator (scudo: the reader's nodes and display lists, not
/// this library's own blocks) gives its freed pages back to the system:
/// bionic's `mallopt(M_PURGE, 0)`.
pub(crate) fn purge() {
    const M_PURGE: i32 = -101;
    extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    // SAFETY: a libc call with no pointers; it frees nothing in use.
    unsafe {
        mallopt(M_PURGE, 0);
    }
}
