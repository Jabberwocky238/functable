//! The vtable itself: [`FnSet`], and how to fill it for one type, [`FnSetOf`].

/// A set of function pointers: the hand-written vtable. Implement it on a `Copy` struct whose
/// fields are `fn` pointers; the struct is the whole interface.
///
/// # `#[derive(Clone, Copy, FnSet)]`
///
/// Derives this trait (`Clone` and `Copy` stay the caller's to derive) and, given
/// `#[fnset(Bound)]`, the blanket `impl<T: Bound> FnSetOf<T>` that fills every field, so the
/// caller writes no `unsafe`:
///
/// | field | filled with |
/// |---|---|
/// | `name: fn(This<'_>, A..) -> R` | `T::name(&T, a..)` |
/// | `name: fn(ThisMut<'_>, A..) -> R` | `T::name(&mut T, a..)` |
/// | `name: fn(A..) -> R` | `T::name(a..)` |
/// | `#[fnset(method = m)]` | as above, calling `T::m` |
/// | `#[fnset(const = C)]` | `\|\| T::C` |
/// | `#[fnset(with = expr)]` | `expr` (may name `T`) |
///
/// ```
/// use functable::{FnSet, FnSetOf, Obj, This, ThisMut};
///
/// trait Shape { const SIDES: u32; fn area(&self) -> f64; fn grow(&mut self, by: f64); }
/// struct Square(f64);
/// impl Shape for Square {
///     const SIDES: u32 = 4;
///     fn area(&self) -> f64 { self.0 * self.0 }
///     fn grow(&mut self, by: f64) { self.0 += by; }
/// }
///
/// #[derive(Clone, Copy, FnSet)]
/// #[fnset(Shape)]
/// struct ShapeFns {
///     area: fn(This<'_>) -> f64,
///     grow: fn(ThisMut<'_>, f64),
///     #[fnset(const = SIDES)]
///     sides: fn() -> u32,
/// }
///
/// let sq = Square(3.0);
/// let o: Obj<'_, ShapeFns> = Obj::new(&sq);
/// assert_eq!(((o.vtable().area)(o.this()), (o.vtable().sides)()), (9.0, 4));
/// ```
///
/// The parameter is `T` unless named: `#[fnset(I: Insn)]`. Bounds are free:
/// `#[fnset(for<'b> Tr<'b>)]`, or `#[fnset(Tr + 'static)]` when a receiver function returns a borrow of the receiver. A
/// generic vtable struct keeps its own parameters beside `T`. Without `#[fnset(..)]` only
/// `FnSet` is derived.
///
/// A field that is not a `fn` pointer needs `with`:
///
/// ```compile_fail
/// #[derive(Clone, Copy, functable::FnSet)]
/// #[fnset(Default)]
/// struct Bad { n: u32 }
/// ```
///
/// Fields may be higher-ranked (`for<'a> fn(&mut Cx<'a>) -> Out<'a>`). A generic function
/// coerces to one only when its lifetime is late-bound (not named in a `where` bound): write
/// `fn f<T: for<'b> Tr<'b>>(cx: &mut Cx<'_>)`, not `fn f<'a, T: Tr<'a>>(..)`.
pub trait FnSet: Copy + 'static {
    /// Which types this set admits, for threads: [`Threads<SEND, SYNC>`](Threads). A handle
    /// built on the set ([`Obj`](crate::Obj), [`Buckets`](crate::Buckets), ...) only accepts
    /// types that are `Send` (when `SEND`) and `Sync` (when `SYNC`), and in return may cross
    /// threads as the equivalent reference would. [`Local`] admits every type.
    type Threads: Threading;
}

/// The thread constraint of an [`FnSet`]: every type it admits is `Send` when `SEND`, `Sync`
/// when `SYNC`.
///
/// | handle | `Send` when | `Sync` when |
/// |---|---|---|
/// | [`Obj`](crate::Obj), [`Thin`](crate::Thin), [`Bucket`](crate::Bucket) (like `&T`) | `SYNC` | `SYNC` |
/// | [`ObjMut`](crate::ObjMut), [`ThinMut`](crate::ThinMut), [`BucketMut`](crate::BucketMut) (like `&mut T`) | `SEND` | `SYNC` |
/// | [`Buckets`](crate::Buckets) (owns `T`s) | `SEND` | `SYNC` |
///
/// The check is made where a value enters a handle (`Obj::new`, `Buckets::extend`, ...), so it
/// holds whatever `FnSetOf` impls exist. `#[derive(FnSet)]` reads the constraint off
/// `#[fnset(..)]` (`Send` / `Sync` among the bounds), `#[vtable]` off the trait's supertraits.
///
/// A thread-safe set's handles cross threads:
///
/// ```
/// use functable::{vtable, Obj};
///
/// #[vtable]
/// trait Probe: Send + Sync { fn value(&self) -> u32; }
/// impl Probe for u32 { fn value(&self) -> u32 { *self } }
///
/// let (a, b) = (1u32, 2u32);
/// let objs: [Obj<'_, ProbeVtable>; 2] = [Obj::new(&a), Obj::new(&b)];
/// let sum: u32 = std::thread::scope(|s| {
///     let hs = objs.map(|o| s.spawn(move || o.value()));
///     hs.into_iter().map(|h| h.join().unwrap()).sum()
/// });
/// assert_eq!(sum, 3);
/// ```
///
/// A local set's do not:
///
/// ```compile_fail,E0271
/// use functable::{vtable, Obj};
///
/// #[vtable]
/// trait Probe { fn value(&self) -> u32; }
/// impl Probe for u32 { fn value(&self) -> u32 { *self } }
///
/// let a = 1u32;
/// let o: Obj<'_, ProbeVtable> = Obj::new(&a);
/// std::thread::scope(|s| { s.spawn(move || o.value()); }); // `Obj<ProbeVtable>` is not `Send`
/// ```
///
/// And a thread-safe set refuses a type that is not `Sync`, even through a hand-written
/// `FnSetOf` impl:
///
/// ```compile_fail,E0277
/// use core::cell::Cell;
/// use functable::{FnSet, FnSetOf, Obj, This};
///
/// trait Probe { fn value(&self) -> u32; }
/// impl Probe for Cell<u32> { fn value(&self) -> u32 { self.get() } }
///
/// #[derive(Clone, Copy, FnSet)]
/// #[fnset(Probe + Send + Sync)]
/// struct ProbeFns { value: fn(This<'_>) -> u32 }
/// impl FnSetOf<Cell<u32>> for ProbeFns {
///     const VTABLE: &'static Self = &ProbeFns { value: |_| 0 };
/// }
///
/// let c = Cell::new(1);
/// let o: Obj<'_, ProbeFns> = Obj::new(&c); // `Cell<u32>: Sync` is not satisfied
/// ```
pub struct Threads<const SEND: bool, const SYNC: bool>;

/// Admits every type; handles stay on their thread.
pub type Local = Threads<false, false>;

/// Admits only `Send + Sync` types; handles cross threads like the references they stand for.
pub type Shared = Threads<true, true>;

mod sealed {
    pub trait Sealed {}
    pub trait SealedFor<M> {}
}

/// Implemented by every [`Threads<SEND, SYNC>`](Threads); sealed.
pub trait Threading: sealed::Sealed {}

impl<const SEND: bool, const SYNC: bool> sealed::Sealed for Threads<SEND, SYNC> {}
impl<const SEND: bool, const SYNC: bool> Threading for Threads<SEND, SYNC> {}

/// `T` meets the thread constraint `M` (`T: Send` if `M` demands it, `T: Sync` likewise). Implemented
/// for every type that does; sealed.
pub trait Admits<M>: sealed::SealedFor<M> {}

impl<T: ?Sized> sealed::SealedFor<Threads<false, false>> for T {}
impl<T: ?Sized> Admits<Threads<false, false>> for T {}
impl<T: ?Sized + Send> sealed::SealedFor<Threads<true, false>> for T {}
impl<T: ?Sized + Send> Admits<Threads<true, false>> for T {}
impl<T: ?Sized + Sync> sealed::SealedFor<Threads<false, true>> for T {}
impl<T: ?Sized + Sync> Admits<Threads<false, true>> for T {}
impl<T: ?Sized + Send + Sync> sealed::SealedFor<Threads<true, true>> for T {}
impl<T: ?Sized + Send + Sync> Admits<Threads<true, true>> for T {}

/// Fills an [`FnSet`] for the type `T`, at compile time.
///
/// The usual implementation is a blanket one over a trait, each field the address of `T`'s
/// function:
///
/// ```
/// use functable::{FnSet, FnSetOf};
///
/// trait Shape { const SIDES: u32; fn area(size: f64) -> f64; }
/// struct Square;
/// impl Shape for Square { const SIDES: u32 = 4; fn area(s: f64) -> f64 { s * s } }
///
/// #[derive(Clone, Copy)]
/// struct ShapeFns { area: fn(f64) -> f64, sides: fn() -> u32 }
/// impl FnSet for ShapeFns { type Threads = functable::Local; }
/// impl<T: Shape> FnSetOf<T> for ShapeFns {
///     const VTABLE: &'static Self = &ShapeFns { area: T::area, sides: || T::SIDES };
/// }
///
/// let fns = <ShapeFns as FnSetOf<Square>>::OF;
/// assert_eq!(((fns.area)(3.0), (fns.sides)()), (9.0, 4));
/// ```
///
/// Only [`VTABLE`](Self::VTABLE) is written by hand: a reference to a constant is promoted to a
/// single read-only copy in the binary (what rustc does for its own vtables), so every
/// [`Obj`](crate::Obj) / [`Thin`](crate::Thin) of `T` shares it. The compiler cannot promote
/// `&V::OF` for a generic `V` (it might have interior mutability), which is why the reference
/// is the required item and the value is derived from it, not the other way round.
pub trait FnSetOf<T: ?Sized>: FnSet {
    /// The set for `T`, one shared copy.
    const VTABLE: &'static Self;
    /// The set for `T`, by value (to embed in a record or a table).
    const OF: Self = *Self::VTABLE;
}

#[cfg(test)]
mod tests {
    use super::{FnSet, FnSetOf};

    trait Shape {
        const SIDES: u32;
        fn area(size: f64) -> f64;
    }

    struct Square;
    struct Triangle;

    impl Shape for Square {
        const SIDES: u32 = 4;
        fn area(s: f64) -> f64 {
            s * s
        }
    }

    impl Shape for Triangle {
        const SIDES: u32 = 3;
        fn area(s: f64) -> f64 {
            s * s * 3f64.sqrt() / 4.0
        }
    }

    #[derive(Clone, Copy)]
    struct ShapeFns {
        area: fn(f64) -> f64,
        sides: fn() -> u32,
    }

    impl FnSet for ShapeFns {
        type Threads = super::Local;
    }

    impl<T: Shape> FnSetOf<T> for ShapeFns {
        const VTABLE: &'static Self = &ShapeFns {
            area: T::area,
            sides: || T::SIDES,
        };
    }

    /// A borrowed context with a lifetime, to check higher-ranked fields.
    struct Cx<'a>(&'a str);

    trait Named<'a> {
        fn name(cx: &Cx<'a>) -> &'a str;
    }

    impl<'a> Named<'a> for Square {
        fn name(cx: &Cx<'a>) -> &'a str {
            cx.0
        }
    }

    #[derive(Clone, Copy)]
    struct NamedFns {
        name: for<'a> fn(&Cx<'a>) -> &'a str,
    }

    impl FnSet for NamedFns {
        type Threads = super::Local;
    }

    /// Late-bound `'a`: the bound names `'b`, not the argument's lifetime.
    fn name_of<'a, T: for<'b> Named<'b>>(cx: &Cx<'a>) -> &'a str {
        T::name(cx)
    }

    impl<T: for<'b> Named<'b>> FnSetOf<T> for NamedFns {
        const VTABLE: &'static Self = &NamedFns { name: name_of::<T> };
    }

    #[test]
    fn set_of_type() {
        let sq = <ShapeFns as FnSetOf<Square>>::OF;
        let tr = <ShapeFns as FnSetOf<Triangle>>::OF;
        assert_eq!(((sq.area)(3.0), (sq.sides)()), (9.0, 4));
        assert_eq!((tr.sides)(), 3);
        let named = <NamedFns as FnSetOf<Square>>::OF;
        let text = *b"sq";
        let borrowed = core::str::from_utf8(&text).unwrap();
        assert_eq!((named.name)(&Cx(borrowed)), "sq");
    }

    #[test]
    fn vtable_is_shared() {
        let a: *const ShapeFns = <ShapeFns as FnSetOf<Square>>::VTABLE;
        let b: *const ShapeFns = <ShapeFns as FnSetOf<Square>>::VTABLE;
        assert_eq!(a, b);
    }
}
