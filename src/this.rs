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
