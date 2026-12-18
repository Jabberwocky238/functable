//! A registry keyed by `K`, for sets only known at run time (plugins, names from files).

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::borrow::Borrow;

use crate::FnSetOf;

/// A stable position in an [`FnTable`]: look the key up once, keep the slot, index with it on
/// the hot path (`table[slot]`, one bounds check, no compare).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Slot(usize);

impl Slot {
    pub fn index(self) -> usize {
        self.0
    }
}

/// Entries keyed by `K`, in insertion order, each also reachable by its [`Slot`].
///
/// Inserting a key already present replaces the value **in place**: the slot stays valid and
/// the order is that of the first insertion. `V` is the caller's record: a bare
/// [`FnSet`](crate::FnSet), or a struct holding one or more of them beside per-type data.
#[derive(Clone, Debug)]
pub struct FnTable<K, V> {
    index: BTreeMap<K, Slot>,
    keys: Vec<K>,
    values: Vec<V>,
}

impl<K, V> Default for FnTable<K, V> {
    fn default() -> Self {
        Self {
            index: BTreeMap::new(),
            keys: Vec::new(),
            values: Vec::new(),
        }
    }
}

impl<K: Ord + Clone, V> FnTable<K, V> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds `value` under `key`; an existing `key` keeps its slot and gets the new value.
    pub fn insert(&mut self, key: K, value: V) -> Slot {
        if let Some(&s) = self.index.get(&key) {
            self.values[s.0] = value;
            return s;
        }
        let s = Slot(self.values.len());
        self.index.insert(key.clone(), s);
        self.keys.push(key);
        self.values.push(value);
        s
    }

    /// Adds `T`'s vtable under `key` (when the record is the bare set).
    pub fn register<T: ?Sized>(&mut self, key: K) -> Slot
    where
        V: FnSetOf<T>,
    {
        self.insert(key, <V as FnSetOf<T>>::OF)
    }

    /// Changes the value under `key` in place; `false` when absent.
    pub fn update<Q: Ord + ?Sized>(&mut self, key: &Q, f: impl FnOnce(&mut V)) -> bool
    where
        K: Borrow<Q>,
    {
        match self.index.get(key) {
            Some(&s) => {
                f(&mut self.values[s.0]);
                true
            }
            None => false,
        }
    }

    pub fn slot<Q: Ord + ?Sized>(&self, key: &Q) -> Option<Slot>
    where
        K: Borrow<Q>,
    {
        self.index.get(key).copied()
    }

    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.slot(key).map(|s| &self.values[s.0])
    }

    /// The value at `slot`; `None` for a slot of another (larger) table.
    pub fn at(&self, slot: Slot) -> Option<&V> {
        self.values.get(slot.0)
    }

    pub fn key(&self, slot: Slot) -> Option<&K> {
        self.keys.get(slot.0)
    }

    /// The values in slot order: a dense array, for building a jump table or indexing by
    /// `slot.index()` directly.
    pub fn values(&self) -> &[V] {
        &self.values
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// `(slot, key, value)` in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (Slot, &K, &V)> + '_ {
        self.keys.iter().zip(&self.values).enumerate().map(|(i, (k, v))| (Slot(i), k, v))
    }

    /// Moves every entry of `other` in, in its order (same rule as [`insert`](Self::insert));
    /// returns, for each of `other`'s slots, the slot it has now.
    pub fn extend(&mut self, other: Self) -> Vec<Slot> {
        other.keys.into_iter().zip(other.values).map(|(k, v)| self.insert(k, v)).collect()
    }
}

impl<K, V> core::ops::Index<Slot> for FnTable<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, slot: Slot) -> &V {
        &self.values[slot.0]
    }
}

#[cfg(test)]
mod tests {
    use super::{FnTable, Slot};
    use crate::{FnSet, FnSetOf};
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    trait Shape {
        const SIDES: u32;
    }
    struct Square;
    struct Triangle;
    impl Shape for Square {
        const SIDES: u32 = 4;
    }
    impl Shape for Triangle {
        const SIDES: u32 = 3;
    }

    #[derive(Clone, Copy)]
    struct ShapeFns {
        sides: fn() -> u32,
    }
    impl FnSet for ShapeFns {
        type Threads = crate::Local;
    }
    impl<T: Shape> FnSetOf<T> for ShapeFns {
        const VTABLE: &'static Self = &ShapeFns { sides: || T::SIDES };
    }

    #[test]
    fn table() {
        let mut t: FnTable<String, ShapeFns> = FnTable::new();
        assert_eq!(t.register::<Square>("square".into()), Slot(0));
        let tri = t.register::<Triangle>("triangle".into());
        assert_eq!(t.slot("triangle"), Some(tri));
        assert_eq!(t.get("square").map(|f| (f.sides)()), Some(4));
        assert_eq!((t[tri].sides)(), 3);
        assert_eq!(t.key(Slot(0)).map(String::as_str), Some("square"));
        assert!(t.get("circle").is_none());
        assert!(t.at(Slot(9)).is_none());

        // the same key again: value replaced, slot kept
        assert_eq!(t.register::<Triangle>("square".into()), Slot(0));
        assert_eq!(t.get("square").map(|f| (f.sides)()), Some(3));
        assert!(t.update("square", |f| *f = <ShapeFns as FnSetOf<Square>>::OF));
        assert!(!t.update("circle", |_| ()));
        assert_eq!(t.len(), 2);

        let mut more: FnTable<String, ShapeFns> = FnTable::new();
        more.register::<Triangle>("triangle".into());
        more.register::<Square>("box".into());
        assert_eq!(t.extend(more), vec![Slot(1), Slot(2)]);
        let order: Vec<_> = t.iter().map(|(s, k, f)| (s.index(), k.as_str(), (f.sides)())).collect();
        assert_eq!(order, vec![(0, "square", 4), (1, "triangle", 3), (2, "box", 4)]);
        assert_eq!(t.values().len(), 3);
    }

    /// A record holding a set beside per-type data, the other common shape of `V`.
    #[test]
    fn record_with_data() {
        struct Record {
            name: &'static str,
            fns: ShapeFns,
        }
        fn record<T: Shape>(name: &'static str) -> Record {
            Record {
                name,
                fns: <ShapeFns as FnSetOf<T>>::OF,
            }
        }
        let mut t: FnTable<u32, Record> = FnTable::new();
        let s = t.insert(7, record::<Square>("sq"));
        assert_eq!((t[s].name, (t[s].fns.sides)()), ("sq", 4));
    }
}
