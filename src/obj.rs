//! Fat pointers with a hand-written vtable: a made-by-hand `&dyn` / `&mut dyn`.

use core::marker::PhantomData;
use core::ptr::NonNull;

use crate::{Admits, FnSet, FnSetOf, This, ThisMut, Threads};

/// `(data, &vtable)`: a shared borrow of some `T`, with `T`'s [`FnSet`] `V`.
///
/// Two words, `Copy`, like `&dyn Trait`; unlike it, `V` is any struct of function pointers the
/// caller chose, read as plain data: `(obj.vtable().f)(obj.this(), ..)`.
#[derive(Clone, Copy)]
pub struct Obj<'a, V: FnSet> {
    this: This<'a>,
    vtable: &'a V,
}

impl<'a, V: FnSet> Obj<'a, V> {
    /// Erases `value`, keeping `T`'s vtable beside it.
    #[inline]
    pub fn new<T>(value: &'a T) -> Self
    where
        V: FnSetOf<T>,
        T: Admits<V::Threads>,
    {
        Self {
            this: This::new(value),
            vtable: <V as FnSetOf<T>>::VTABLE,
        }
    }

    /// Pairs a receiver with a vtable.
    ///
    /// # Safety
    /// `vtable` must be the one for the type `this` was erased from.
    pub unsafe fn from_parts(this: This<'a>, vtable: &'a V) -> Self {
        Self { this, vtable }
    }

    #[inline]
    pub fn vtable(self) -> &'a V {
        self.vtable
    }

    #[inline]
    pub fn this(self) -> This<'a> {
        self.this
    }

    /// Both, for `let (v, this) = obj.parts(); (v.f)(this)`.
    #[inline]
    pub fn parts(self) -> (&'a V, This<'a>) {
        (self.vtable, self.this)
    }

    /// Identifies the vtable, hence the type: sort or group objects by it so runs of one type
    /// call the same target (the indirect branch then predicts), or split them into per-type
    /// batches.
    #[inline]
    pub fn type_key(self) -> *const V {
        core::ptr::from_ref(self.vtable)
    }

    /// Same object and same vtable.
    pub fn ptr_eq(self, other: Self) -> bool {
        self.this.addr() == other.this.addr() && core::ptr::eq(self.vtable, other.vtable)
    }
}

// SAFETY: `Obj` stands for `&T`, and every `T` it was built from is `Sync` (checked by
// `Admits` in `new`); `&T` is `Send` and `Sync` exactly then.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Send for Obj<'_, V> {}
// SAFETY: as above.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for Obj<'_, V> {}

/// `(data, &vtable)` over an exclusive borrow; see [`Obj`].
pub struct ObjMut<'a, V: FnSet> {
    ptr: NonNull<()>,
    vtable: &'a V,
    _borrow: PhantomData<&'a mut ()>,
}

impl<'a, V: FnSet> ObjMut<'a, V> {
    #[inline]
    pub fn new<T>(value: &'a mut T) -> Self
    where
        V: FnSetOf<T>,
        T: Admits<V::Threads>,
    {
        Self {
            ptr: NonNull::from(value).cast(),
            vtable: <V as FnSetOf<T>>::VTABLE,
            _borrow: PhantomData,
        }
    }

    /// Pairs an exclusively borrowed value with a vtable.
    ///
    /// # Safety
    /// `ptr` must point to a value exclusively borrowed for `'a`, of the type `vtable` is for.
    pub unsafe fn from_parts(ptr: NonNull<()>, vtable: &'a V) -> Self {
        Self {
            ptr,
            vtable,
            _borrow: PhantomData,
        }
    }

    #[inline]
    pub fn vtable(&self) -> &'a V {
        self.vtable
    }

    /// The receiver for one call; take it again for the next.
    #[inline]
    pub fn this_mut(&mut self) -> ThisMut<'_> {
        // SAFETY: exclusive borrow of `self`, which holds the exclusive borrow of the value.
        unsafe { ThisMut::from_ptr(self.ptr) }
    }

    /// A shared view, for the functions that take [`This`].
    #[inline]
    pub fn as_obj(&self) -> Obj<'_, V> {
        Obj {
            // SAFETY: shared borrow of `self`; no exclusive use while it lives.
            this: unsafe { This::from_ptr(self.ptr) },
            vtable: self.vtable,
        }
    }
}

// SAFETY: `ObjMut` stands for `&mut T`, which is `Send` when `T: Send`, checked in `new`.
unsafe impl<V: FnSet<Threads = Threads<true, SYNC>>, const SYNC: bool> Send for ObjMut<'_, V> {}
// SAFETY: `&mut T` is `Sync` when `T: Sync`, checked in `new`.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for ObjMut<'_, V> {}

#[cfg(test)]
mod tests {
    use super::{Obj, ObjMut};
    use crate::{FnSet, FnSetOf, This, ThisMut};

    trait Counter {
        fn get(&self) -> u32;
        fn bump(&mut self, by: u32);
    }

    struct Ones(u32);
    struct Tens(u32);

    impl Counter for Ones {
        fn get(&self) -> u32 {
            self.0
        }
        fn bump(&mut self, by: u32) {
            self.0 += by;
        }
    }

    impl Counter for Tens {
        fn get(&self) -> u32 {
            self.0 * 10
        }
        fn bump(&mut self, by: u32) {
            self.0 += by * 10;
        }
    }

    #[derive(Clone, Copy)]
    struct CounterFns {
        get: fn(This<'_>) -> u32,
        bump: fn(ThisMut<'_>, u32),
    }

    impl FnSet for CounterFns {
        type Threads = crate::Local;
    }

    impl<T: Counter> FnSetOf<T> for CounterFns {
        // SAFETY: only paired with a `T`.
        const VTABLE: &'static Self = &CounterFns {
            get: |this| unsafe { this.cast::<T>() }.get(),
            bump: |this, by| unsafe { this.cast::<T>() }.bump(by),
        };
    }

    #[test]
    fn shared() {
        let (a, b) = (Ones(3), Tens(3));
        let objs: [Obj<'_, CounterFns>; 2] = [Obj::new(&a), Obj::new(&b)];
        let got: [u32; 2] = objs.map(|o| {
            let (v, this) = o.parts();
            (v.get)(this)
        });
        assert_eq!(got, [3, 30]);
        assert!(objs[0].ptr_eq(objs[0]));
        assert!(!objs[0].ptr_eq(objs[1]));
    }

    #[test]
    fn exclusive() {
        let mut t = Tens(1);
        let mut o: ObjMut<'_, CounterFns> = ObjMut::new(&mut t);
        let v = o.vtable();
        (v.bump)(o.this_mut(), 2);
        (v.bump)(o.this_mut(), 1);
        let shared = o.as_obj();
        assert_eq!((shared.vtable().get)(shared.this()), 310);
        assert_eq!(t.0, 31);
    }
}
