//! Counts what the engine allocates.
//!
//! The memory limit of QuickJS itself is not enough: the host would not know that the
//! limit was reached, and JavaScript can often catch the error and go on.
#![allow(unsafe_code)]

use std::ptr::null_mut;
use std::sync::Arc;

use rquickjs::allocator::{Allocator, RustAllocator};

use crate::state::Shared;

/// Refuses an allocation over the limit, and says so to [`Shared`].
pub struct Counting {
    used: usize,
    limit: usize,
    shared: Arc<Shared>,
}

impl Counting {
    pub fn new(limit: usize, shared: Arc<Shared>) -> Self {
        Self {
            used: 0,
            limit,
            shared,
        }
    }

    /// Whether `size` more bytes fit, when `freed` bytes go away.
    fn fits(&self, freed: usize, size: usize) -> bool {
        let used = self.used.saturating_sub(freed).saturating_add(size);
        if used > self.limit {
            self.shared.memory_is_full();
        }
        used <= self.limit
    }

    /// Counts a new allocation.
    ///
    /// # Safety
    /// `new` is null or came from [`RustAllocator`].
    unsafe fn count(&mut self, freed: usize, new: *mut u8) -> *mut u8 {
        if !new.is_null() {
            // SAFETY: `new` is an allocation of `RustAllocator`, see above.
            let size = unsafe { RustAllocator::usable_size(new) };
            self.used = self.used.saturating_sub(freed).saturating_add(size);
        }
        new
    }
}

// SAFETY: every pointer comes from `RustAllocator`, which keeps these rules, and goes
// back to it unchanged. A null pointer is an allowed answer for "no memory".
unsafe impl Allocator for Counting {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.fits(0, size) {
            return null_mut();
        }
        // SAFETY: the pointer comes from `RustAllocator`.
        unsafe { self.count(0, RustAllocator.alloc(size)) }
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !self.fits(0, count.saturating_mul(size)) {
            return null_mut();
        }
        // SAFETY: the pointer comes from `RustAllocator`.
        unsafe { self.count(0, RustAllocator.calloc(count, size)) }
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        if ptr.is_null() {
            return;
        }
        // SAFETY: the caller gives a pointer of this allocator, so of `RustAllocator`.
        unsafe {
            let size = RustAllocator::usable_size(ptr);
            self.used = self.used.saturating_sub(size);
            RustAllocator.dealloc(ptr);
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        if ptr.is_null() {
            return self.alloc(new_size);
        }
        // SAFETY: the caller gives a pointer of this allocator, so of `RustAllocator`.
        // When the result is null, the old allocation is still there and still counted.
        unsafe {
            let old = RustAllocator::usable_size(ptr);
            if !self.fits(old, new_size) {
                return null_mut();
            }
            self.count(old, RustAllocator.realloc(ptr, new_size))
        }
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: the caller gives a pointer of this allocator, so of `RustAllocator`.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}
