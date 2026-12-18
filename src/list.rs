//! Compile-time lists of types, turned into vtables: static dispatch over a closed set.

use crate::{FnSet, FnSetOf};

/// The empty list. A list is `(A, (B, (C, Nil)))`; [`types!`](crate::types) writes it.
pub struct Nil;

/// A list of types, each with a vtable `V`. Position `i` in the list is the type's id.
pub trait TypeList<V: FnSet> {
    /// How many types.
    const LEN: usize;

    /// The vtable of the `i`-th type. Compiles to a chain of compares the optimiser usually
    /// folds when `i` is known; for a run-time `i` prefer a [`JumpTable`](crate::JumpTable).
    fn nth(i: usize) -> Option<V>;

    /// Runs `f` on the `i`-th type's vtable; `None` past the end.
    ///
    /// Unlike a [`JumpTable`](crate::JumpTable) lookup, every branch calls `f` with a
    /// **constant** vtable, so after inlining the function pointers become direct calls the
    /// optimiser can inline: the chain folds into one `match` over `i`, handlers inlined.
    /// Use it for a closed, small set on a hot path.
    fn dispatch<R>(i: usize, f: impl FnOnce(V) -> R) -> Option<R>;

    /// Every vtable, in order.
    fn for_each(f: &mut impl FnMut(usize, V)) {
        Self::for_each_from(0, f);
    }

    #[doc(hidden)]
    fn for_each_from(start: usize, f: &mut impl FnMut(usize, V));
}

impl<V: FnSet> TypeList<V> for Nil {
    const LEN: usize = 0;

    fn nth(_: usize) -> Option<V> {
        None
    }

    // Forced: plain `#[inline]` leaves the chain uninlined (typelist 8.3 -> 9.4 ms in tests/dispatch.rs).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn dispatch<R>(_: usize, _: impl FnOnce(V) -> R) -> Option<R> {
        None
    }

    fn for_each_from(_: usize, _: &mut impl FnMut(usize, V)) {}
}

impl<V: FnSetOf<H>, H, Tail: TypeList<V>> TypeList<V> for (H, Tail) {
    const LEN: usize = 1 + Tail::LEN;

    #[inline]
    fn nth(i: usize) -> Option<V> {
        if i == 0 {
            Some(<V as FnSetOf<H>>::OF)
        } else {
            Tail::nth(i - 1)
        }
    }

    // Forced: plain `#[inline]` leaves the chain uninlined (typelist 8.3 -> 9.4 ms in tests/dispatch.rs).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn dispatch<R>(i: usize, f: impl FnOnce(V) -> R) -> Option<R> {
        if i == 0 {
            Some(f(<V as FnSetOf<H>>::OF))
        } else {
            Tail::dispatch(i - 1, f)
        }
    }

    fn for_each_from(start: usize, f: &mut impl FnMut(usize, V)) {
        f(start, <V as FnSetOf<H>>::OF);
        Tail::for_each_from(start + 1, f);
    }
}

/// The list's vtables as an array of `N` slots, computed at compile time; slots past the list
/// are `None`. A list longer than `N` fails to compile (const evaluation error).
pub trait TypeRow<V: FnSet, const N: usize>: TypeList<V> {
    const ROW: [Option<V>; N];
}

impl<V: FnSet, const N: usize> TypeRow<V, N> for Nil {
    const ROW: [Option<V>; N] = [None; N];
}

impl<V: FnSetOf<H>, H, Tail: TypeRow<V, N>, const N: usize> TypeRow<V, N> for (H, Tail) {
    const ROW: [Option<V>; N] = {
        assert!(Self::LEN <= N, "TypeRow: more types than slots");
        let tail = Tail::ROW;
        let mut row = [None; N];
        row[0] = Some(<V as FnSetOf<H>>::OF);
        let mut i = 1;
        while i < N {
            row[i] = tail[i - 1];
            i += 1;
        }
        row
    };
}

/// `types![A, B, C]` is the list `(A, (B, (C, Nil)))`.
#[macro_export]
macro_rules! types {
    () => { $crate::Nil };
    ($head:ty $(, $rest:ty)* $(,)?) => { ($head, $crate::types![$($rest),*]) };
}

#[cfg(test)]
mod tests {
    use super::{Nil, TypeList, TypeRow};
    use crate::{FnSet, FnSetOf};

    trait Id {
        const ID: u32;
    }
    struct A;
    struct B;
    struct C;
    impl Id for A {
        const ID: u32 = 10;
    }
    impl Id for B {
        const ID: u32 = 20;
    }
    impl Id for C {
        const ID: u32 = 30;
    }

    #[derive(Clone, Copy)]
    struct IdFns {
        id: fn() -> u32,
    }
    impl FnSet for IdFns {
        type Threads = crate::Local;
    }
    impl<T: Id> FnSetOf<T> for IdFns {
        const VTABLE: &'static Self = &IdFns { id: || T::ID };
    }

    type Abc = crate::types![A, B, C];

    #[test]
    fn list() {
        assert_eq!(<Abc as TypeList<IdFns>>::LEN, 3);
        assert_eq!(<Nil as TypeList<IdFns>>::LEN, 0);
        assert_eq!(<Abc as TypeList<IdFns>>::nth(1).map(|f| (f.id)()), Some(20));
        assert!(<Abc as TypeList<IdFns>>::nth(3).is_none());
        assert_eq!(<Abc as TypeList<IdFns>>::dispatch(2, |f| (f.id)() + 1), Some(31));
        assert_eq!(<Abc as TypeList<IdFns>>::dispatch(3, |f| (f.id)()), None);
        let mut seen = [0u32; 3];
        <Abc as TypeList<IdFns>>::for_each(&mut |i, f| seen[i] = (f.id)());
        assert_eq!(seen, [10, 20, 30]);
    }

    #[test]
    fn row_is_const() {
        const ROW: [Option<IdFns>; 4] = <Abc as TypeRow<IdFns, 4>>::ROW;
        let ids = ROW.map(|f| f.map(|f| (f.id)()));
        assert_eq!(ids, [Some(10), Some(20), Some(30), None]);
    }
}
