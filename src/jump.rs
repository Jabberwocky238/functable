//! Dense jump tables: index → vtable (or a bare `fn`), built at compile time.

use crate::{FnSet, FnSetOf};

/// `N` entries in a flat array: the run-time half of a `match`, one load and one indirect call.
///
/// Build it in a `const` (no allocation, no `static`): start from a fallback with
/// [`filled`](Self::filled), place types with [`with_type`](Self::with_type) or whole
/// [`TypeRow`](crate::TypeRow)s with [`from_row`](Self::from_row). A 256-entry table indexed by
/// a `u8` ([`byte`](JumpTable::byte)) needs no bounds check at all, the usual bytecode case.
///
/// ```
/// use functable::JumpTable;
///
/// type Op = fn(&mut Vec<i64>);
/// fn nop(_: &mut Vec<i64>) {}
/// fn add(s: &mut Vec<i64>) { let b = s.pop().unwrap(); *s.last_mut().unwrap() += b; }
/// fn dup(s: &mut Vec<i64>) { s.push(*s.last().unwrap()); }
///
/// const OPS: JumpTable<Op, 256> = JumpTable::filled(nop as Op).with(1, add).with(2, dup);
///
/// let mut stack = vec![5];
/// for b in [2u8, 1, 0, 2, 1] { (OPS.byte(b))(&mut stack); }
/// assert_eq!(stack, vec![20]);
/// ```
#[derive(Clone, Copy)]
pub struct JumpTable<V, const N: usize> {
    entries: [V; N],
}

impl<V: Copy, const N: usize> JumpTable<V, N> {
    /// Every entry `fallback`.
    pub const fn filled(fallback: V) -> Self {
        Self {
            entries: [fallback; N],
        }
    }

    /// Entry `i` set to `v` (const builder). Out of range is a compile error in a `const`.
    #[must_use]
    pub const fn with(mut self, i: usize, v: V) -> Self {
        self.entries[i] = v;
        self
    }

    /// `row[i]` where present, `fallback` elsewhere.
    pub const fn from_row(row: [Option<V>; N], fallback: V) -> Self {
        let mut entries = [fallback; N];
        let mut i = 0;
        while i < N {
            if let Some(v) = row[i] {
                entries[i] = v;
            }
            i += 1;
        }
        Self { entries }
    }

    pub fn set(&mut self, i: usize, v: V) {
        self.entries[i] = v;
    }

    #[inline]
    pub fn get(&self, i: usize) -> Option<&V> {
        self.entries.get(i)
    }

    /// # Safety
    /// `i < N`.
    #[inline]
    pub unsafe fn get_unchecked(&self, i: usize) -> &V {
        // SAFETY: the caller vouches for `i < N`.
        unsafe { self.entries.get_unchecked(i) }
    }

    pub fn as_slice(&self) -> &[V] {
        &self.entries
    }

    pub const fn len(&self) -> usize {
        N
    }

    pub const fn is_empty(&self) -> bool {
        N == 0
    }
}

impl<V: FnSet, const N: usize> JumpTable<V, N> {
    /// Entry `i` set to `T`'s vtable (const builder).
    #[must_use]
    pub const fn with_type<T>(self, i: usize) -> Self
    where
        V: FnSetOf<T>,
    {
        self.with(i, <V as FnSetOf<T>>::OF)
    }
}

impl<V: Copy> JumpTable<V, 256> {
    /// The entry for byte `b`: every `u8` is in range, so there is no bounds check.
    #[inline]
    pub fn byte(&self, b: u8) -> &V {
        &self.entries[usize::from(b)]
    }
}

impl<V, const N: usize> core::ops::Index<usize> for JumpTable<V, N> {
    type Output = V;

    #[inline]
    fn index(&self, i: usize) -> &V {
        &self.entries[i]
    }
}

#[cfg(test)]
mod tests {
    use super::JumpTable;
    use crate::{FnSet, FnSetOf, TypeRow};

    trait Op {
        fn run(acc: i64, arg: i64) -> i64;
    }
    struct Add;
    struct Mul;
    struct Neg;
    struct Bad;
    impl Op for Add {
        fn run(a: i64, b: i64) -> i64 {
            a + b
        }
    }
    impl Op for Mul {
        fn run(a: i64, b: i64) -> i64 {
            a * b
        }
    }
    impl Op for Neg {
        fn run(a: i64, _: i64) -> i64 {
            -a
        }
    }
    impl Op for Bad {
        fn run(_: i64, _: i64) -> i64 {
            i64::MIN
        }
    }

    #[derive(Clone, Copy)]
    struct OpFns {
        run: fn(i64, i64) -> i64,
    }
    impl FnSet for OpFns {
        type Threads = crate::Local;
    }
    impl<T: Op> FnSetOf<T> for OpFns {
        const VTABLE: &'static Self = &OpFns { run: T::run };
    }

    #[test]
    fn from_type_row() {
        const T: JumpTable<OpFns, 256> = JumpTable::from_row(
            <crate::types![Add, Mul, Neg] as TypeRow<OpFns, 256>>::ROW,
            <OpFns as FnSetOf<Bad>>::OF,
        );
        let prog = [(0u8, 5), (1, 3), (2, 0), (0, 1)];
        let acc = prog.iter().fold(1, |acc, &(op, arg)| (T.byte(op).run)(acc, arg));
        assert_eq!(acc, -17);
        assert_eq!((T.byte(200).run)(0, 0), i64::MIN);
    }

    #[test]
    fn builder() {
        const T: JumpTable<OpFns, 4> = JumpTable::filled(<OpFns as FnSetOf<Bad>>::OF)
            .with_type::<Add>(1)
            .with_type::<Mul>(3);
        assert_eq!((T[1].run)(2, 3), 5);
        assert_eq!((T[3].run)(2, 3), 6);
        assert_eq!((T[0].run)(2, 3), i64::MIN);
        assert!(T.get(4).is_none());
        assert_eq!(T.len(), 4);
    }
}
