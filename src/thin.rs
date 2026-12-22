//! The vtable pointer stored with the object (C++ `vptr` layout), so a handle is one word.

use core::marker::PhantomData;
use core::mem::{align_of, offset_of, size_of};
use core::ptr::NonNull;

use crate::{Admits, FnSet, FnSetOf, This, ThisMut, Threads};

/// A value with its vtable pointer stored right in front of it.
///
/// `#[repr(C)] { vptr, value }`: [`Thin`] points at `value` and finds the vtable one pointer
/// before it, so the handle is a single word (half of [`Obj`](crate::Obj)), handy to keep in
/// arrays, queues or node links. `T` may not be aligned more strictly than a pointer (checked at
/// compile time), so no padding ever sits between the two fields.
#[repr(C)]
pub struct Virtual<'v, V: FnSet, T> {
    vptr: &'v V,
    value: T,
}

impl<'v, V: FnSet, T> Virtual<'v, V, T> {
    /// Stores `value` behind `T`'s vtable.
    pub fn new(value: T) -> Self
    where
        V: FnSetOf<T>,
        T: Admits<V::Threads>,
    {
        const {
            assert!(
                align_of::<T>() <= align_of::<&V>(),
                "Virtual: T is aligned more strictly than a pointer"
            );
        }
        Self {
            vptr: <V as FnSetOf<T>>::VTABLE,
            value,
        }
    }

    pub fn value(&self) -> &T {
        &self.value
    }

    pub fn value_mut(&mut self) -> &mut T {
        &mut self.value
    }

    pub fn into_inner(self) -> T {
        self.value
    }

    pub fn vtable(&self) -> &'v V {
        self.vptr
    }

    /// Address of `value`, derived from the whole struct so it may also read the vptr.
    #[inline]
    fn value_ptr(whole: NonNull<Self>) -> NonNull<()> {
        // SAFETY: in bounds of the same allocation.
        unsafe { whole.cast::<u8>().add(offset_of!(Self, value)).cast() }
    }

    /// The one-word shared handle.
    #[inline]
    pub fn thin(&self) -> Thin<'_, V> {
        Thin {
            value: Self::value_ptr(NonNull::from(self)),
            _borrow: PhantomData,
        }
    }

    /// The one-word exclusive handle.
    #[inline]
    pub fn thin_mut(&mut self) -> ThinMut<'_, V> {
        ThinMut {
            value: Self::value_ptr(NonNull::from(self)),
            _borrow: PhantomData,
        }
    }
}

/// Reads the vptr in front of `value`.
///
/// # Safety
/// `value` must be the `value` field of a live `Virtual<'a, V, _>`.
#[inline]
unsafe fn vptr_before<'a, V: FnSet>(value: NonNull<()>) -> &'a V {
    const { assert!(size_of::<&V>() == size_of::<usize>()) };
    // SAFETY: `repr(C)` with no padding (alignment checked in `Virtual::new`): the vptr ends
    // exactly where the value starts.
    unsafe { *value.cast::<&'a V>().as_ptr().sub(1) }
}

/// A one-word shared handle to a [`Virtual`].
#[derive(Clone, Copy)]
pub struct Thin<'a, V: FnSet> {
    value: NonNull<()>,
    _borrow: PhantomData<&'a V>,
}

impl<'a, V: FnSet> Thin<'a, V> {
    #[inline]
    pub fn vtable(self) -> &'a V {
        // SAFETY: built from a `Virtual` borrowed for `'a`.
        unsafe { vptr_before(self.value) }
    }

    #[inline]
    pub fn this(self) -> This<'a> {
        // SAFETY: the value is borrowed (shared) for `'a`.
        unsafe { This::from_ptr(self.value) }
    }

    #[inline]
    pub fn parts(self) -> (&'a V, This<'a>) {
        (self.vtable(), self.this())
    }

    /// The handle as a plain pointer, to keep where a lifetime cannot be written (an
    /// `AtomicPtr` in a table shared by threads); [`from_raw`](Self::from_raw) turns it back.
    #[inline]
    pub fn into_raw(self) -> NonNull<()> {
        self.value
    }

    /// The handle [`into_raw`](Self::into_raw) gave, borrowed for `'a` again.
    ///
    /// # Safety
    /// `raw` must come from `into_raw` of a `Thin<'_, V>` with this same `V`, and its
    /// [`Virtual`] must stay alive, not moved nor exclusively borrowed, for `'a`. Across threads,
    /// `V::Threads` must allow what sending the `Thin` itself would need.
    #[inline]
    pub unsafe fn from_raw(raw: NonNull<()>) -> Self {
        Self {
            value: raw,
            _borrow: PhantomData,
        }
    }
}

// SAFETY: `Thin` stands for `&T` with `T: Sync` (checked in `Virtual::new`).
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Send for Thin<'_, V> {}
// SAFETY: as above.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for Thin<'_, V> {}

/// A one-word exclusive handle to a [`Virtual`].
pub struct ThinMut<'a, V: FnSet> {
    value: NonNull<()>,
    _borrow: PhantomData<&'a mut V>,
}

impl<'a, V: FnSet> ThinMut<'a, V> {
    #[inline]
    pub fn vtable(&self) -> &'a V {
        // SAFETY: built from a `Virtual` borrowed for `'a`.
        unsafe { vptr_before(self.value) }
    }

    #[inline]
    pub fn this_mut(&mut self) -> ThisMut<'_> {
        // SAFETY: exclusive borrow of `self`, which holds the exclusive borrow of the value.
        unsafe { ThisMut::from_ptr(self.value) }
    }

    #[inline]
    pub fn as_thin(&self) -> Thin<'_, V> {
        Thin {
            value: self.value,
            _borrow: PhantomData,
        }
    }
}

// SAFETY: `ThinMut` stands for `&mut T`: `Send` when `T: Send` (checked in `Virtual::new`).
unsafe impl<V: FnSet<Threads = Threads<true, SYNC>>, const SYNC: bool> Send for ThinMut<'_, V> {}
// SAFETY: `Sync` when `T: Sync`.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for ThinMut<'_, V> {}

#[cfg(test)]
mod tests {
    use super::Virtual;
    use crate::{FnSet, FnSetOf, This, ThisMut};
    use core::mem::size_of;

    trait Speak {
        fn len(&self) -> usize;
        fn grow(&mut self);
    }

    struct Small(u8);
    struct Wide(u64, u64);

    impl Speak for Small {
        fn len(&self) -> usize {
            usize::from(self.0)
        }
        fn grow(&mut self) {
            self.0 += 1;
        }
    }

    impl Speak for Wide {
        fn len(&self) -> usize {
            usize::try_from(self.0 + self.1).unwrap()
        }
        fn grow(&mut self) {
            self.1 += 100;
        }
    }

    #[derive(Clone, Copy)]
    struct SpeakFns {
        len: fn(This<'_>) -> usize,
        grow: fn(ThisMut<'_>),
    }

    impl FnSet for SpeakFns {
        type Threads = crate::Local;
    }

    impl<T: Speak> FnSetOf<T> for SpeakFns {
        // SAFETY: only paired with a `T`.
        const VTABLE: &'static Self = &SpeakFns {
            len: |this| unsafe { this.cast::<T>() }.len(),
            grow: |this| unsafe { this.cast::<T>() }.grow(),
        };
    }

    #[test]
    fn one_word_handles() {
        assert_eq!(size_of::<super::Thin<'_, SpeakFns>>(), size_of::<usize>());
        let mut small: Virtual<'_, SpeakFns, Small> = Virtual::new(Small(7));
        let wide: Virtual<'_, SpeakFns, Wide> = Virtual::new(Wide(1, 2));
        let handles = [small.thin(), wide.thin()];
        let lens = handles.map(|h| {
            let (v, this) = h.parts();
            (v.len)(this)
        });
        assert_eq!(lens, [7, 3]);

        let mut h = small.thin_mut();
        let v = h.vtable();
        (v.grow)(h.this_mut());
        (v.grow)(h.this_mut());
        assert_eq!((v.len)(h.as_thin().this()), 9);
        assert_eq!(small.into_inner().0, 9);
    }

    #[test]
    fn zero_sized_value() {
        struct Unit;
        impl Speak for Unit {
            fn len(&self) -> usize {
                42
            }
            fn grow(&mut self) {}
        }
        let u: Virtual<'_, SpeakFns, Unit> = Virtual::new(Unit);
        let t = u.thin();
        assert_eq!((t.vtable().len)(t.this()), 42);
    }
}
