//! [`Blocks`]: a list that threads grow together, whose items never move.

extern crate std;

use alloc::boxed::Box;
use alloc::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

/// How many pieces it takes for 2^31 items.
const PIECES: usize = 31;

/// The first item in place, then pieces of 2, 4, 8, ... items, each allocated when first asked for.
/// An item starts as zeros.
///
/// # Safety
/// `T` is valid as zeros, and needs no drop.
pub(crate) struct Blocks<T> {
    first: T,
    /// Null until there is more than one item, so that a list costs little to make.
    pieces: AtomicPtr<Pieces<T>>,
}

type Pieces<T> = [AtomicPtr<T>; PIECES];

impl<T> Blocks<T> {
    /// # Safety
    /// `T` must be valid as all zeros. It is never dropped.
    pub(crate) const unsafe fn new() -> Self {
        // SAFETY: as the caller promises.
        Self { first: unsafe { MaybeUninit::zeroed().assume_init() }, pieces: AtomicPtr::new(ptr::null_mut()) }
    }

    fn layout(piece: usize) -> Layout {
        Layout::array::<T>(2 << piece).expect("a piece fits in memory")
    }

    pub(crate) fn get(&self, at: usize) -> &T {
        if at == 0 {
            return &self.first;
        }
        let piece = (at + 1).ilog2() as usize - 1;
        // SAFETY: null, or from `Box::into_raw` in `make`; freed only with `self`.
        let pieces = unsafe { self.pieces.load(Ordering::Acquire).as_ref() }.unwrap_or_else(|| self.make());
        let mut first = pieces[piece].load(Ordering::Acquire);
        if first.is_null() {
            first = Self::allocate(&pieces[piece], piece);
        }
        // SAFETY: the piece has 2 * 2^piece items, the first of which is number 2 * 2^piece - 1, and
        // lives as long as `self`.
        unsafe { &*first.add(at + 1 - (2 << piece)) }
    }

    #[cold]
    fn make(&self) -> &Pieces<T> {
        let new = Box::into_raw(Box::new([const { AtomicPtr::new(ptr::null_mut()) }; PIECES]));
        match self.pieces.compare_exchange(ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire) {
            // SAFETY: just made; freed only with `self`.
            Ok(_) => unsafe { &*new },
            // SAFETY: `new` was never shared; `first` as in `get`.
            Err(first) => unsafe {
                drop(Box::from_raw(new));
                &*first
            },
        }
    }

    #[cold]
    fn allocate(at: &AtomicPtr<T>, piece: usize) -> *mut T {
        let layout = Self::layout(piece);
        // SAFETY: an item is not zero-sized.
        let new = unsafe { alloc_zeroed(layout) }.cast::<T>();
        if new.is_null() {
            handle_alloc_error(layout);
        }
        match at.compare_exchange(ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => new,
            Err(first) => {
                // SAFETY: allocated just above, never shared.
                unsafe { dealloc(new.cast(), layout) };
                first
            }
        }
    }
}

impl<T> Drop for Blocks<T> {
    fn drop(&mut self) {
        let pieces = *self.pieces.get_mut();
        if pieces.is_null() {
            return;
        }
        // SAFETY: from `Box::into_raw` in `make`; nobody else has the list any more.
        let mut pieces = unsafe { Box::from_raw(pieces) };
        for (piece, first) in pieces.iter_mut().enumerate() {
            let first = *first.get_mut();
            if !first.is_null() {
                // SAFETY: allocated in `allocate` with this layout.
                unsafe { dealloc(first.cast(), Self::layout(piece)) };
            }
        }
    }
}
