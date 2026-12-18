//! Values stored by type: one contiguous array per type, for batch dispatch.

use alloc::vec::Vec;
use core::any::TypeId;
use core::mem::{ManuallyDrop, size_of};
use core::ptr::NonNull;

use crate::{Admits, FnSet, FnSetOf, Obj, This, ThisSlice, ThisSliceMut, Threads};

/// One type's values: the parts of a `Vec<T>`, with what is needed to use them without `T`.
struct Group<V: 'static> {
    type_id: TypeId,
    vtable: &'static V,
    ptr: NonNull<u8>,
    len: usize,
    cap: usize,
    size: usize,
    /// `drop_vec::<T>`: rebuilds the `Vec<T>` and drops it.
    drop: unsafe fn(NonNull<u8>, usize, usize),
}

/// # Safety
/// `(ptr, len, cap)` must be the parts of a `Vec<T>` not used again.
unsafe fn drop_vec<T>(ptr: NonNull<u8>, len: usize, cap: usize) {
    // SAFETY: the caller hands over the parts of a live `Vec<T>`.
    drop(unsafe { Vec::from_raw_parts(ptr.cast::<T>().as_ptr(), len, cap) });
}

impl<V: 'static> Group<V> {
    fn new<T: 'static>(vtable: &'static V) -> Self {
        let mut v = ManuallyDrop::new(Vec::<T>::new());
        Self {
            type_id: TypeId::of::<T>(),
            vtable,
            ptr: NonNull::new(v.as_mut_ptr()).expect("Vec pointer is never null").cast(),
            len: 0,
            cap: v.capacity(),
            size: size_of::<T>(),
            drop: drop_vec::<T>,
        }
    }

    /// Runs `f` on the group as the `Vec<T>` it is.
    ///
    /// # Safety
    /// `T` must be this group's type.
    unsafe fn with_vec<T, R>(&mut self, f: impl FnOnce(&mut Vec<T>) -> R) -> R {
        // SAFETY: the caller vouches for `T`; the parts are put back below, so the `Vec` is not
        // dropped here.
        let mut v = ManuallyDrop::new(unsafe {
            Vec::from_raw_parts(self.ptr.cast::<T>().as_ptr(), self.len, self.cap)
        });
        let r = f(&mut v);
        self.ptr = NonNull::new(v.as_mut_ptr()).expect("Vec pointer is never null").cast();
        self.len = v.len();
        self.cap = v.capacity();
        r
    }
}

impl<V: 'static> Drop for Group<V> {
    fn drop(&mut self) {
        // SAFETY: the parts are this group's `Vec<T>`, and `drop` is `drop_vec::<T>`.
        unsafe { (self.drop)(self.ptr, self.len, self.cap) };
    }
}

/// Values of several types behind one vtable `V`, stored **by type**: each type's values sit in
/// their own contiguous array.
///
/// This is the fast way to run a function over many objects of a few types: instead of one
/// indirect call per object (whose target changes unpredictably), a batch function from the
/// vtable is called once per type and loops over that type's array, monomorphised and inlined
/// (see [`vtable`](crate::vtable)'s `#[batch]`). Typed access ([`slice`](Self::slice)) hands a
/// group straight to generic code.
///
/// Order: groups in the order their type was first pushed, values within a group in push order;
/// [`iter`](Self::iter) and every batch function follow it.
///
/// Types are told apart by [`TypeId`], hence `T: 'static`.
///
/// Threads: `Send` / `Sync` as the set's [`Threads`] allows (`V::Threads`). For parallel batch
/// work, split a type's values with [`Bucket::chunks`] / [`BucketMut::chunks_mut`] and hand the
/// pieces to scoped threads (they are `Send` when the set admits only `Sync` / `Send` types).
pub struct Buckets<V: FnSet> {
    groups: Vec<Group<V>>,
    len: usize,
}

impl<V: FnSet> Default for Buckets<V> {
    fn default() -> Self {
        Self {
            groups: Vec::new(),
            len: 0,
        }
    }
}

/// Adds many values of one type: the group is looked up once, not per value (the fast way to
/// fill; [`push`](Buckets::push) finds the group every time).
impl<V, T> Extend<T> for Buckets<V>
where
    V: FnSetOf<T>,
    T: Admits<V::Threads> + 'static,
{
    fn extend<I: IntoIterator<Item = T>>(&mut self, values: I) {
        // SAFETY: the group holds `T`s (found or created by `TypeId::of::<T>`).
        let added = unsafe {
            self.group_of::<T>().with_vec::<T, _>(|v| {
                let before = v.len();
                v.extend(values);
                v.len() - before
            })
        };
        self.len += added;
    }
}

impl<V: FnSet> Buckets<V> {
    pub fn new() -> Self {
        Self::default()
    }

    fn group_index<T: 'static>(&self) -> Option<usize> {
        let id = TypeId::of::<T>();
        self.groups.iter().position(|g| g.type_id == id)
    }

    /// Adds `value` to its type's group.
    pub fn push<T>(&mut self, value: T)
    where
        V: FnSetOf<T>,
        T: Admits<V::Threads> + 'static,
    {
        // SAFETY: the group holds `T`s (found or created by `TypeId::of::<T>`).
        unsafe { self.group_of::<T>().with_vec::<T, _>(|v| v.push(value)) };
        self.len += 1;
    }

    /// The group of `T`, created if new.
    fn group_of<T>(&mut self) -> &mut Group<V>
    where
        V: FnSetOf<T>,
        T: Admits<V::Threads> + 'static,
    {
        let i = self.group_index::<T>().unwrap_or_else(|| {
            self.groups.push(Group::new::<T>(<V as FnSetOf<T>>::VTABLE));
            self.groups.len() - 1
        });
        &mut self.groups[i]
    }

    /// The values of type `T` (empty if none were pushed).
    pub fn slice<T: 'static>(&self) -> &[T] {
        match self.group_index::<T>() {
            // SAFETY: the group holds `len` `T`s, borrowed with `self`.
            Some(i) => unsafe {
                let g = &self.groups[i];
                core::slice::from_raw_parts(g.ptr.cast::<T>().as_ptr(), g.len)
            },
            None => &[],
        }
    }

    /// The values of type `T`, mutably (empty if none were pushed).
    pub fn slice_mut<T: 'static>(&mut self) -> &mut [T] {
        match self.group_index::<T>() {
            // SAFETY: the group holds `len` `T`s, borrowed exclusively with `self`.
            Some(i) => unsafe {
                let g = &self.groups[i];
                core::slice::from_raw_parts_mut(g.ptr.cast::<T>().as_ptr(), g.len)
            },
            None => &mut [],
        }
    }

    /// How many values in all.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// One [`Bucket`] per type: its vtable and its values, for batch functions.
    pub fn groups(&self) -> impl Iterator<Item = Bucket<'_, V>> + '_ {
        self.groups.iter().map(|g| Bucket {
            vtable: g.vtable,
            size: g.size,
            // SAFETY: the group holds `len` values of the vtable's type, borrowed with `self`.
            items: unsafe { ThisSlice::from_raw(g.ptr.cast(), g.len) },
        })
    }

    /// One [`BucketMut`] per type.
    pub fn groups_mut(&mut self) -> impl Iterator<Item = BucketMut<'_, V>> + '_ {
        self.groups.iter_mut().map(|g| BucketMut {
            vtable: g.vtable,
            size: g.size,
            // SAFETY: as in `groups`, borrowed exclusively with `self`; groups do not overlap.
            items: unsafe { ThisSliceMut::from_raw(g.ptr.cast(), g.len) },
        })
    }

    /// Every value as an [`Obj`], in bucket order.
    pub fn iter(&self) -> impl Iterator<Item = Obj<'_, V>> + '_ {
        self.groups.iter().flat_map(|g| {
            (0..g.len).map(move |i| {
                // SAFETY: element `i` of the group, borrowed with `self`, paired with its
                // type's vtable.
                unsafe {
                    let ptr = g.ptr.add(i * g.size).cast::<()>();
                    Obj::from_parts(This::from_ptr(ptr), g.vtable)
                }
            })
        })
    }

    /// Every value as an [`ObjMut`](crate::ObjMut), in bucket order.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = crate::ObjMut<'_, V>> + '_ {
        self.groups.iter_mut().flat_map(|g| {
            let (ptr, size, vtable) = (g.ptr, g.size, g.vtable);
            (0..g.len).map(move |i| {
                // SAFETY: element `i` of the group, borrowed exclusively with `self` (each element
                // handed out once), paired with its type's vtable.
                unsafe { crate::ObjMut::from_parts(ptr.add(i * size).cast(), vtable) }
            })
        })
    }
}

// SAFETY: `Buckets` owns its values: moving it moves them (`T: Send`, checked in `push`), and
// `&Buckets` lends `&T` (`T: Sync`). The vtables are shared constants of `fn` pointers.
unsafe impl<V: FnSet<Threads = Threads<true, SYNC>>, const SYNC: bool> Send for Buckets<V> {}
// SAFETY: as above.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for Buckets<V> {}

/// One type's values in a [`Buckets`], shared (like `&[T]`).
#[derive(Clone, Copy)]
pub struct Bucket<'a, V> {
    vtable: &'a V,
    size: usize,
    items: ThisSlice<'a>,
}

// SAFETY: stands for `&[T]` with `T: Sync` (checked in `Buckets::push`).
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Send for Bucket<'_, V> {}
// SAFETY: as above.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for Bucket<'_, V> {}

impl<'a, V> Bucket<'a, V> {
    pub fn vtable(&self) -> &'a V {
        self.vtable
    }

    pub fn items(&self) -> ThisSlice<'a> {
        self.items
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The first `mid` values and the rest.
    pub fn split_at(self, mid: usize) -> (Self, Self) {
        let len = self.items.len();
        assert!(mid <= len, "split_at: {mid} > {len}");
        let ptr = self.items.ptr();
        // SAFETY: two disjoint parts of the same borrowed slice of one type.
        let (head, tail) = unsafe {
            (
                ThisSlice::from_raw(ptr, mid),
                ThisSlice::from_raw(ptr.byte_add(mid * self.size), len - mid),
            )
        };
        (Self { items: head, ..self }, Self { items: tail, ..self })
    }

    /// Pieces of at most `n` values (`n > 0`), e.g. one per thread.
    pub fn chunks(self, n: usize) -> impl Iterator<Item = Self> {
        assert!(n > 0, "chunks: n must be positive");
        let mut rest = Some(self);
        core::iter::from_fn(move || {
            let b = rest.take().filter(|b| !b.is_empty())?;
            let at = n.min(b.len());
            let (head, tail) = b.split_at(at);
            rest = Some(tail);
            Some(head)
        })
    }
}

/// One type's values in a [`Buckets`], exclusive (like `&mut [T]`).
pub struct BucketMut<'a, V> {
    vtable: &'a V,
    size: usize,
    items: ThisSliceMut<'a>,
}

// SAFETY: stands for `&mut [T]`: `Send` when `T: Send` (checked in `Buckets::push`).
unsafe impl<V: FnSet<Threads = Threads<true, SYNC>>, const SYNC: bool> Send for BucketMut<'_, V> {}
// SAFETY: `Sync` when `T: Sync`.
unsafe impl<V: FnSet<Threads = Threads<SEND, true>>, const SEND: bool> Sync for BucketMut<'_, V> {}

impl<'a, V> BucketMut<'a, V> {
    pub fn vtable(&self) -> &'a V {
        self.vtable
    }

    pub fn items_mut(&mut self) -> ThisSliceMut<'_> {
        self.items.reborrow()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// The first `mid` values and the rest.
    pub fn split_at_mut(self, mid: usize) -> (Self, Self) {
        let len = self.items.len();
        assert!(mid <= len, "split_at_mut: {mid} > {len}");
        let ptr = self.items.ptr();
        // SAFETY: two disjoint parts of the same exclusively borrowed slice of one type.
        let (head, tail) = unsafe {
            (
                ThisSliceMut::from_raw(ptr, mid),
                ThisSliceMut::from_raw(ptr.byte_add(mid * self.size), len - mid),
            )
        };
        let (vtable, size) = (self.vtable, self.size);
        (Self { vtable, size, items: head }, Self { vtable, size, items: tail })
    }

    /// Pieces of at most `n` values (`n > 0`), e.g. one per thread.
    pub fn chunks_mut(self, n: usize) -> impl Iterator<Item = Self> {
        assert!(n > 0, "chunks_mut: n must be positive");
        let mut rest = Some(self);
        core::iter::from_fn(move || {
            let b = rest.take().filter(|b| !b.is_empty())?;
            let at = n.min(b.len());
            let (head, tail) = b.split_at_mut(at);
            rest = Some(tail);
            Some(head)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::Buckets;
    use crate::{FnSet, FnSetOf, This, ThisSlice, ThisSliceMut};
    use alloc::rc::Rc;
    use alloc::string::String;
    use alloc::vec::Vec;
    use core::cell::Cell;

    trait Shape {
        fn area(&self) -> f64;
        fn grow(&mut self);
    }
    struct Square(f64);
    struct Circle(f64);
    impl Shape for Square {
        fn area(&self) -> f64 {
            self.0 * self.0
        }
        fn grow(&mut self) {
            self.0 += 1.0;
        }
    }
    impl Shape for Circle {
        fn area(&self) -> f64 {
            3.0 * self.0 * self.0
        }
        fn grow(&mut self) {
            self.0 += 10.0;
        }
    }

    impl Shape for String {
        fn area(&self) -> f64 {
            f64::from(u32::try_from(self.len()).unwrap())
        }
        fn grow(&mut self) {
            self.push('!');
        }
    }

    #[derive(Clone, Copy)]
    struct ShapeFns {
        area: fn(This<'_>) -> f64,
        area_batch: fn(ThisSlice<'_>, &mut [f64]),
        grow_batch: fn(ThisSliceMut<'_>),
    }
    impl FnSet for ShapeFns {
        type Threads = crate::Local;
    }
    impl<T: Shape> FnSetOf<T> for ShapeFns {
        // SAFETY: only paired with `T`s.
        const VTABLE: &'static Self = &ShapeFns {
            area: |this| T::area(unsafe { this.cast::<T>() }),
            area_batch: |xs, out| {
                for (o, x) in out.iter_mut().zip(unsafe { xs.cast::<T>() }) {
                    *o = x.area();
                }
            },
            grow_batch: |xs| unsafe { xs.cast::<T>() }.iter_mut().for_each(T::grow),
        };
    }

    #[test]
    fn grouped_by_type() {
        let mut b: Buckets<ShapeFns> = Buckets::new();
        b.push(Square(1.0));
        b.push(Circle(1.0));
        b.push(Square(2.0));
        assert_eq!((b.len(), b.groups().count()), (3, 2));
        assert_eq!(b.slice::<Square>().iter().map(|s| s.0).collect::<Vec<_>>(), [1.0, 2.0]);
        assert_eq!(b.slice::<u8>(), &[] as &[u8]);

        // per object, bucket order
        let areas: Vec<f64> = b.iter().map(|o| (o.vtable().area)(o.this())).collect();
        assert_eq!(areas, [1.0, 4.0, 3.0]);

        // batch: one call per type
        for mut g in b.groups_mut() {
            (g.vtable().grow_batch)(g.items_mut());
        }
        let mut out = [0.0; 3];
        let mut at = 0;
        for g in b.groups() {
            (g.vtable().area_batch)(g.items(), &mut out[at..at + g.len()]);
            at += g.len();
        }
        assert_eq!(out, [4.0, 9.0, 363.0]);

        b.slice_mut::<Circle>()[0].0 = 0.0;
        assert_eq!(b.slice::<Circle>()[0].area(), 0.0);
    }

    /// Values are dropped exactly once, zero-sized types work.
    #[test]
    fn drops_and_zsts() {
        struct Counted(Rc<Cell<u32>>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }
        impl Shape for Counted {
            fn area(&self) -> f64 {
                0.0
            }
            fn grow(&mut self) {}
        }
        struct Unit;
        impl Shape for Unit {
            fn area(&self) -> f64 {
                7.0
            }
            fn grow(&mut self) {}
        }

        let drops = Rc::new(Cell::new(0));
        {
            let mut b: Buckets<ShapeFns> = Buckets::new();
            for _ in 0..100 {
                b.push(Counted(drops.clone()));
                b.push(Unit);
                b.push(String::from("ab"));
            }
            for mut g in b.groups_mut() {
                (g.vtable().grow_batch)(g.items_mut());
            }
            let total: f64 = b.iter().map(|o| (o.vtable().area)(o.this())).sum();
            assert_eq!(total, 100.0 * (0.0 + 7.0 + 3.0));
            assert_eq!(drops.get(), 0);
        }
        assert_eq!(drops.get(), 100);
    }

    #[test]
    fn extend_one_group() {
        let mut b: Buckets<ShapeFns> = Buckets::new();
        b.push(Square(1.0));
        b.extend([2.0, 3.0].map(Circle));
        b.extend((2..4).map(|i| Square(f64::from(i))));
        b.extend(core::iter::empty::<Circle>());
        assert_eq!((b.len(), b.groups().count()), (5, 2));
        let sides: Vec<f64> = b.slice::<Square>().iter().map(|s| s.0).collect();
        assert_eq!(sides, [1.0, 2.0, 3.0]);
        assert_eq!(b.slice::<Circle>().len(), 2);
    }
}
