//! The process's global allocator: the system heap, or, in a build with the
//! `mimalloc` feature, mimalloc when `VICTORY_HEAP=mi` is set.
//!
//! The translator makes about 37 small allocations per console instruction,
//! all on the Windows process heap, and at 32 threads the shader phase of a
//! precompile spends a large part of its time in that heap's locks. mimalloc
//! keeps a heap per thread and takes those locks off the path. The choice is
//! made once, at the first allocation of the process, and never changes: a
//! block must be freed by the heap that made it.
//!
//! Without the `mimalloc` feature (the shipped build) the library is not
//! linked and `VICTORY_HEAP` is not read: every block comes from the system
//! heap, exactly as before. The library cannot be left linked and dormant:
//! on Windows it hooks process start-up and thread exit, reserves address
//! space for its page map and reads its own `MIMALLOC_*` variables before
//! `main`, whatever the switch says. With the feature, `VICTORY_HEAP` unset
//! or anything but `mi` still allocates from the system heap, but with those
//! start-up hooks in place. Whether the title's image still gets its
//! preferred base and how peak commit moves has to be checked in a play
//! session (a build with the feature, and one without) before the default
//! changes.
//!
//! The allocator cannot allocate, so the variable is read with
//! `GetEnvironmentVariableW` into a stack buffer, not through `std::env`
//! (which allocates a `String`) and not through `switch.rs` (which caches in
//! a map).

use std::alloc::{GlobalAlloc, Layout, System};
#[cfg(feature = "mimalloc")]
use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

/// The heaps a block can live in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Heap {
    /// The operating system's heap (`std::alloc::System`).
    System,
    /// mimalloc, linked in statically (the `mimalloc` feature).
    #[cfg(feature = "mimalloc")]
    Mimalloc,
}

/// The choice, as a byte: 0 not made yet, 1 system heap, 2 mimalloc.
#[cfg(feature = "mimalloc")]
static CHOICE: AtomicU8 = AtomicU8::new(0);

/// The value that selects mimalloc, as UTF-16 (`mi`).
#[cfg(feature = "mimalloc")]
const MI: [u16; 2] = [b'm' as u16, b'i' as u16];

/// The heap for a value of `VICTORY_HEAP` (`None`: the variable is unset).
/// Only exactly `mi` selects mimalloc, so a stray value cannot switch the
/// whole process to a different heap by accident.
#[cfg(feature = "mimalloc")]
pub(crate) fn heap_for(value: Option<&[u16]>) -> Heap {
    match value {
        Some(v) if v == MI => Heap::Mimalloc,
        _ => Heap::System,
    }
}

/// Reads `VICTORY_HEAP` without allocating and picks the heap.
#[cfg(all(feature = "mimalloc", windows))]
fn read_choice() -> Heap {
    use windows_sys::Win32::System::Environment::GetEnvironmentVariableW;

    // "VICTORY_HEAP" and a terminating zero.
    const NAME: [u16; 13] = {
        let text = *b"VICTORY_HEAP\0";
        let mut out = [0u16; 13];
        let mut i = 0;
        while i < 13 {
            out[i] = text[i] as u16;
            i += 1;
        }
        out
    };
    // One unit more than the longest value that matters, so a longer value
    // shows up as longer instead of being cut to `mi`.
    let mut buf = [0u16; 4];
    // SAFETY: NAME is zero-terminated and buf is a writable array of the
    // length passed; the call allocates nothing.
    let got = unsafe { GetEnvironmentVariableW(NAME.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) }
        as usize;
    // 0 is unset (or empty). A result at or over the buffer length means the
    // value did not fit, so it is not `mi`.
    if got == 0 || got >= buf.len() {
        return Heap::System;
    }
    heap_for(Some(&buf[..got]))
}

#[cfg(all(feature = "mimalloc", not(windows)))]
fn read_choice() -> Heap {
    Heap::System
}

/// The heap this process uses. Without the `mimalloc` feature it is always
/// the system heap and nothing is read.
#[cfg(not(feature = "mimalloc"))]
#[inline]
pub(crate) fn chosen() -> Heap {
    Heap::System
}

/// The heap this process uses, decided on the first call. Two threads that
/// race on the first call read the same environment, so they agree, and the
/// compare-exchange keeps the first writer's value anyway.
#[cfg(feature = "mimalloc")]
#[inline]
pub(crate) fn chosen() -> Heap {
    match CHOICE.load(Relaxed) {
        1 => Heap::System,
        2 => Heap::Mimalloc,
        _ => {
            let heap = read_choice();
            let want = if heap == Heap::Mimalloc { 2 } else { 1 };
            match CHOICE.compare_exchange(0, want, Relaxed, Relaxed) {
                Ok(_) => heap,
                Err(1) => Heap::System,
                Err(_) => Heap::Mimalloc,
            }
        }
    }
}

/// The global allocator: forwards every call to the heap [`chosen`] picked.
#[cfg(not(feature = "diagnostics"))]
pub(crate) struct Switched;

/// `alloc` on a given heap.
///
/// # Safety
/// The caller's contract for `GlobalAlloc::alloc`.
#[inline]
pub(crate) unsafe fn alloc_in(heap: Heap, layout: Layout) -> *mut u8 {
    match heap {
        // SAFETY: the caller's contract, passed on.
        Heap::System => unsafe { System.alloc(layout) },
        // SAFETY: the caller's contract, passed on.
        #[cfg(feature = "mimalloc")]
        Heap::Mimalloc => unsafe { mimalloc::MiMalloc.alloc(layout) },
    }
}

/// `alloc_zeroed` on a given heap.
///
/// # Safety
/// The caller's contract for `GlobalAlloc::alloc_zeroed`.
#[inline]
pub(crate) unsafe fn alloc_zeroed_in(heap: Heap, layout: Layout) -> *mut u8 {
    match heap {
        // SAFETY: the caller's contract, passed on.
        Heap::System => unsafe { System.alloc_zeroed(layout) },
        // SAFETY: the caller's contract, passed on.
        #[cfg(feature = "mimalloc")]
        Heap::Mimalloc => unsafe { mimalloc::MiMalloc.alloc_zeroed(layout) },
    }
}

/// `dealloc` on a given heap: it must be the heap that made `at`.
///
/// # Safety
/// The caller's contract for `GlobalAlloc::dealloc`, with `at` made by `heap`.
#[inline]
pub(crate) unsafe fn dealloc_in(heap: Heap, at: *mut u8, layout: Layout) {
    match heap {
        // SAFETY: the caller's contract, passed on.
        Heap::System => unsafe { System.dealloc(at, layout) },
        // SAFETY: the caller's contract, passed on.
        #[cfg(feature = "mimalloc")]
        Heap::Mimalloc => unsafe { mimalloc::MiMalloc.dealloc(at, layout) },
    }
}

/// `realloc` on a given heap: it must be the heap that made `at`.
///
/// # Safety
/// The caller's contract for `GlobalAlloc::realloc`, with `at` made by `heap`.
#[inline]
pub(crate) unsafe fn realloc_in(heap: Heap, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
    match heap {
        // SAFETY: the caller's contract, passed on.
        Heap::System => unsafe { System.realloc(at, layout, size) },
        // SAFETY: the caller's contract, passed on.
        #[cfg(feature = "mimalloc")]
        Heap::Mimalloc => unsafe { mimalloc::MiMalloc.realloc(at, layout, size) },
    }
}

#[cfg(not(feature = "diagnostics"))]
// SAFETY: every call goes to one of two allocators that satisfy the
// contract, and the choice between them is fixed for the life of the
// process, so a block is always freed by the heap that made it.
unsafe impl GlobalAlloc for Switched {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { alloc_in(chosen(), layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { alloc_zeroed_in(chosen(), layout) }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract, passed on.
        unsafe { dealloc_in(chosen(), at, layout) }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        // SAFETY: the caller's contract, passed on.
        unsafe { realloc_in(chosen(), at, layout, size) }
    }
}

// The diagnostics build installs its counting allocator (copystat.rs),
// which calls through to the same two heaps; two global allocators do not
// compile.
#[cfg(not(feature = "diagnostics"))]
#[global_allocator]
static HEAP: Switched = Switched;

#[cfg(test)]
mod tests {
    use super::*;

    /// UTF-16 of a test string.
    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[cfg(feature = "mimalloc")]
    #[test]
    fn only_exactly_mi_selects_mimalloc() {
        assert_eq!(heap_for(None), Heap::System);
        assert_eq!(heap_for(Some(&wide(""))), Heap::System);
        assert_eq!(heap_for(Some(&wide("mi"))), Heap::Mimalloc);
        assert_eq!(heap_for(Some(&wide("MI"))), Heap::System);
        assert_eq!(heap_for(Some(&wide("mim"))), Heap::System);
        assert_eq!(heap_for(Some(&wide("1"))), Heap::System);
        assert_eq!(heap_for(Some(&wide("m"))), Heap::System);
    }

    /// Allocates, fills, grows, shrinks, checks and frees at one alignment.
    fn exercise(heap: Heap, align: usize) {
        let layout = Layout::from_size_align(100, align).expect("layout");
        // SAFETY: the layout is non-zero, the block is used only inside its
        // size and freed once by the heap that made it.
        unsafe {
            let at = alloc_in(heap, layout);
            assert!(!at.is_null(), "{heap:?} alloc at align {align}");
            assert_eq!(at as usize % align, 0, "{heap:?} alignment {align}");
            for i in 0..100 {
                at.add(i).write(i as u8 ^ 0x5a);
            }
            // Grow: the first 100 bytes must survive, and the alignment too.
            let grown = realloc_in(heap, at, layout, 5000);
            assert!(!grown.is_null(), "{heap:?} grow at align {align}");
            assert_eq!(
                grown as usize % align,
                0,
                "{heap:?} grown alignment {align}"
            );
            for i in 0..100 {
                assert_eq!(
                    grown.add(i).read(),
                    i as u8 ^ 0x5a,
                    "{heap:?} grown byte {i}"
                );
            }
            // Shrink below the first size.
            let grown_layout = Layout::from_size_align(5000, align).expect("layout");
            let shrunk = realloc_in(heap, grown, grown_layout, 40);
            assert!(!shrunk.is_null(), "{heap:?} shrink at align {align}");
            for i in 0..40 {
                assert_eq!(
                    shrunk.add(i).read(),
                    i as u8 ^ 0x5a,
                    "{heap:?} shrunk byte {i}"
                );
            }
            dealloc_in(
                heap,
                shrunk,
                Layout::from_size_align(40, align).expect("layout"),
            );
        }
    }

    /// Allocates zeroed over bytes that were dirtied and freed before.
    fn exercise_zeroed(heap: Heap, align: usize) {
        let layout = Layout::from_size_align(8192, align).expect("layout");
        // SAFETY: as in `exercise`.
        unsafe {
            // Dirty a block of the same size class and give it back, so a
            // recycled block is the likely answer to the zeroed request.
            let dirty = alloc_in(heap, layout);
            assert!(!dirty.is_null());
            std::ptr::write_bytes(dirty, 0xcd, 8192);
            dealloc_in(heap, dirty, layout);

            let at = alloc_zeroed_in(heap, layout);
            assert!(!at.is_null(), "{heap:?} zeroed at align {align}");
            assert_eq!(at as usize % align, 0, "{heap:?} zeroed alignment {align}");
            for i in 0..8192 {
                assert_eq!(
                    at.add(i).read(),
                    0,
                    "{heap:?} zeroed byte {i} at align {align}"
                );
            }
            dealloc_in(heap, at, layout);
        }
    }

    /// The heaps this build has.
    #[cfg_attr(not(feature = "mimalloc"), allow(unused_mut))]
    fn heaps() -> Vec<Heap> {
        let mut all = vec![Heap::System];
        #[cfg(feature = "mimalloc")]
        all.push(Heap::Mimalloc);
        all
    }

    #[test]
    fn every_heap_alloc_realloc_and_free_at_every_alignment() {
        for heap in heaps() {
            for shift in 0..=12 {
                let align = 1usize << shift;
                exercise(heap, align);
                exercise_zeroed(heap, align);
            }
        }
    }

    /// `read_choice` itself, against the real environment: the buffer length
    /// and the return handling of `GetEnvironmentVariableW`. Nothing else in
    /// the crate reads `VICTORY_HEAP`, so this does not race other tests.
    #[cfg(all(feature = "mimalloc", windows))]
    #[test]
    fn read_choice_reads_the_environment() {
        // SAFETY: the variable is read only by `read_choice`, which only this
        // test calls directly; `chosen` has fixed its value long before any
        // test body runs (the global allocator uses it from the first block).
        unsafe {
            for (value, want) in [
                ("mi", Heap::Mimalloc),
                ("m", Heap::System),
                ("mim", Heap::System),
                // Four units: the call returns 5 for the buffer of 4.
                ("mi12", Heap::System),
                ("MI", Heap::System),
                ("", Heap::System),
            ] {
                std::env::set_var("VICTORY_HEAP", value);
                assert_eq!(read_choice(), want, "VICTORY_HEAP={value:?}");
            }
            std::env::remove_var("VICTORY_HEAP");
            assert_eq!(read_choice(), Heap::System, "VICTORY_HEAP unset");
        }
    }

    #[test]
    fn the_choice_is_fixed_once_made() {
        let first = chosen();
        for _ in 0..8 {
            assert_eq!(chosen(), first);
        }
    }

    #[test]
    fn the_global_allocator_serves_the_process() {
        // Whatever heap this process chose, ordinary collections work and
        // grow through it.
        let mut v: Vec<u64> = Vec::new();
        for i in 0..100_000u64 {
            v.push(i * 3);
        }
        assert_eq!(v[99_999], 299_997);
        let boxed: Box<[u8]> = vec![7u8; 1 << 20].into_boxed_slice();
        assert!(boxed.iter().all(|&b| b == 7));
    }
}
