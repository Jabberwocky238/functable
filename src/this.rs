//! The erased receiver handed to vtable functions.

use core::marker::PhantomData;
use core::ptr::NonNull;

/// A shared borrow of some value whose type the vtable knows and the caller does not.
///
/// A vtable function for `T` gets it as its first argument and turns it back with
/// [`cast::<T>`](Self::cast). It is produced only by [`Obj`](crate::Obj) and
/// [`Thin`](crate::Thin), which pair it with `T`'s own vtable.
#[derive(Clone, Copy)]
pub struct This<'a> {
    ptr: NonNull<()>,
    _borrow: PhantomData<&'a ()>,
}

impl<'a> This<'a> {
    pub(crate) fn new<T>(value: &'a T) -> Self {
        Self {
            ptr: NonNull::from(value).cast(),
            _borrow: PhantomData,
        }
    }

    /// # Safety
    /// `ptr` must point to a value that stays borrowed (shared) for `'a`.
    pub(crate) unsafe fn from_ptr(ptr: NonNull<()>) -> Self {
        Self {
            ptr,
            _borrow: PhantomData,
        }
    }

    /// The value, as the `T` it is.
    ///
    /// # Safety
    /// `T` must be the type this receiver was erased from: true inside the functions of the
    /// [`FnSetOf<T>`](crate::FnSetOf) vtable it was passed to.
    #[inline]
    pub unsafe fn cast<T>(self) -> &'a T {
        // SAFETY: the caller vouches for `T`; the borrow lives for `'a`.
        unsafe { self.ptr.cast::<T>().as_ref() }
    }

    /// The address, for identity checks.
    pub fn addr(self) -> *const () {
        self.ptr.as_ptr()
    }
}

/// An exclusive borrow of some value whose type the vtable knows; see [`This`].
pub struct ThisMut<'a> {
    ptr: NonNull<()>,
    _borrow: PhantomData<&'a mut ()>,
}

impl<'a> ThisMut<'a> {
    /// # Safety
    /// `ptr` must point to a value that stays exclusively borrowed for `'a`.
    pub(crate) unsafe fn from_ptr(ptr: NonNull<()>) -> Self {
        Self {
            ptr,
            _borrow: PhantomData,
        }
    }

    /// The value, as the `T` it is.
    ///
    /// # Safety
    /// Same as [`This::cast`].
    #[inline]
    pub unsafe fn cast<T>(self) -> &'a mut T {
        // SAFETY: the caller vouches for `T`; the exclusive borrow lives for `'a`.
        unsafe { self.ptr.cast::<T>().as_mut() }
    }

    /// A shorter exclusive borrow, to call more than one function on the same receiver.
    pub fn reborrow(&mut self) -> ThisMut<'_> {
        ThisMut {
            ptr: self.ptr,
            _borrow: PhantomData,
        }
    }

    /// A shared view.
    pub fn shared(&self) -> This<'_> {
        // SAFETY: shared borrow of `self`, no exclusive use while it lives.
        unsafe { This::from_ptr(self.ptr) }
    }
}

/// A shared borrow of a slice of values of one type the vtable knows: the receiver of a batch
/// function. Turned back with [`cast::<T>`](Self::cast); produced by
/// [`Buckets`](crate::Buckets).
#[derive(Clone, Copy)]
pub struct ThisSlice<'a> {
    ptr: NonNull<()>,
    len: usize,
    _borrow: PhantomData<&'a ()>,
}

impl<'a> ThisSlice<'a> {
    /// How many results [`map_chunks`](Self::map_chunks) hands over at a time.
    pub const CHUNK: usize = 128;

    /// # Safety
    /// `ptr` must point to `len` initialised values of one type, borrowed (shared) for `'a`.
    #[cfg_attr(not(feature = "alloc"), allow(dead_code))]
    pub(crate) unsafe fn from_raw(ptr: NonNull<()>, len: usize) -> Self {
        Self {
            ptr,
            len,
            _borrow: PhantomData,
        }
    }

    /// The values, as the `T`s they are.
    ///
    /// # Safety
    /// Same as [`This::cast`].
    #[inline]
    pub unsafe fn cast<T>(self) -> &'a [T] {
        // SAFETY: the caller vouches for `T`; `len` values borrowed for `'a`.
        unsafe { core::slice::from_raw_parts(self.ptr.cast::<T>().as_ptr(), self.len) }
    }

    /// Maps every value through `f` and hands the results to `each` in order, [`CHUNK`](Self::CHUNK)
    /// at a time from a buffer on the stack: results never go through memory beyond the cache, and
    /// `each` (behind `dyn`) is called once per chunk, not per value. What `#[batch]` methods
    /// with a result are made of.
    ///
    /// # Safety
    /// Same as [`This::cast`].
    #[inline]
    pub unsafe fn map_chunks<T, R>(self, mut f: impl FnMut(&T) -> R, each: &mut dyn FnMut(&[R])) {
        use core::mem::MaybeUninit;
        let mut buf = [const { MaybeUninit::<R>::uninit() }; Self::CHUNK];
        // SAFETY: the caller vouches for `T`.
        for xs in unsafe { self.cast::<T>() }.chunks(Self::CHUNK) {
            for (o, x) in buf.iter_mut().zip(xs) {
                o.write(f(x));
            }
            // SAFETY: the first `xs.len()` slots were just written.
            let done = unsafe { core::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<R>(), xs.len()) };
            each(done);
            // SAFETY: written above, dropped once (leaked instead if `each` panics).
            unsafe { core::ptr::drop_in_place(done) };
        }
    }

    pub fn len(self) -> usize {
        self.len
    }

    pub fn is_empty(self) -> bool {
        self.len == 0
    }

    #[cfg_attr(not(feature = "alloc"), allow(dead_code))]
    pub(crate) fn ptr(self) -> NonNull<()> {
        self.ptr
    }
}

/// An exclusive borrow of a slice of values of one type; see [`ThisSlice`].
pub struct ThisSliceMut<'a> {
    ptr: NonNull<()>,
    len: usize,
    _borrow: PhantomData<&'a mut ()>,
}

impl<'a> ThisSliceMut<'a> {
    /// # Safety
    /// `ptr` must point to `len` initialised values of one type, borrowed exclusively for `'a`.
    #[cfg_attr(not(feature = "alloc"), allow(dead_code))]
    pub(crate) unsafe fn from_raw(ptr: NonNull<()>, len: usize) -> Self {
        Self {
            ptr,
            len,
            _borrow: PhantomData,
        }
    }

    /// The values, as the `T`s they are.
    ///
    /// # Safety
    /// Same as [`This::cast`].
    #[inline]
    pub unsafe fn cast<T>(self) -> &'a mut [T] {
        // SAFETY: the caller vouches for `T`; `len` values exclusively borrowed for `'a`.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.cast::<T>().as_ptr(), self.len) }
    }

    /// A shorter exclusive borrow.
    pub fn reborrow(&mut self) -> ThisSliceMut<'_> {
        ThisSliceMut {
            ptr: self.ptr,
            len: self.len,
            _borrow: PhantomData,
        }
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[cfg_attr(not(feature = "alloc"), allow(dead_code))]
    pub(crate) fn ptr(&self) -> NonNull<()> {
        self.ptr
    }
}
