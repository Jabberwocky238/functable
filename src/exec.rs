//! Independent work: an [`Execute`] is one task, an [`Executor`] runs a batch of them and hands
//! back their outputs in task order; [`Executor::split`] hands out tasks scope-style.
//!
//! Only the interface lives here: executors implement it elsewhere (a calling-thread one, a
//! thread pool, ...). [`Split`] stores its tasks without `Box<dyn FnOnce>`: every closure is
//! written into one arena next to the others, with a monomorphised function pointer to run it.
//!
//! Two lifetimes, unrelated to each other:
//!
//! * `'t`, the tasks': what a task borrows lives for `'t`, and so does its output, at least
//!   (`Output: 't`): the output may be kept as long as anything the task borrowed.
//! * `'x`, the executor's borrow in [`Executor::execute`]: only for the call. Nothing returned
//!   borrows from the executor, so the outputs outlive it if `'t` does.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, align_of, size_of};

/// One task, living for `'t`, consumed by running it; its output lives at least as long.
pub trait Execute<'t>: Send + 't {
    type Output: Send + 't;

    fn execute(self) -> Self::Output;
}

/// A closure is a task: it lives for `'t`, so must what it returns.
impl<'t, T: Send + 't, F: FnOnce() -> T + Send + 't> Execute<'t> for F {
    type Output = T;

    #[inline]
    fn execute(self) -> T {
        self()
    }
}

/// Runs tasks; the outputs come back in the order the tasks went in.
pub trait Executor {
    /// How many tasks it may run at once.
    fn threads(&self) -> usize;

    /// Runs `tasks`, borrowing the executor for `'x` only: the outputs are the tasks' (`'t`),
    /// not the executor's.
    fn execute<'x, 't, E: Execute<'t>>(&'x self, tasks: Vec<E>) -> Vec<E::Output>;

    /// Runs `tasks` and streams their outputs: each goes to `each`, on the calling thread, in task
    /// order, as soon as it and every earlier one are done: no waiting for the whole batch, no
    /// `Vec` of outputs. Tasks may call the executor again (subtasks) as with
    /// [`execute`](Executor::execute).
    ///
    /// The default collects with [`execute`](Executor::execute) first; executors override it to
    /// stream.
    fn execute_ordered<'x, 't, E: Execute<'t>, F: FnMut(E::Output)>(&'x self, tasks: Vec<E>, each: F) {
        self.execute(tasks).into_iter().for_each(each);
    }

    /// Splits work, as a scope does: `f` hands tasks to [`Split::spawn`]; they may borrow anything
    /// that outlives the call (`'t`), and all of them are done when `split` returns. The tasks go
    /// to the executor as one batch, so any idle thread takes them; a task may `split` again, and
    /// its own tasks are taken the same way.
    ///
    /// If a task panics, the executor decides what happens to the others; a task that is never
    /// run is leaked (not dropped).
    fn split<'t, F: FnOnce(&mut Split<'t>)>(&self, f: F) {
        let mut s = Split { tasks: TaskArena::new() };
        f(&mut s);
        if !s.tasks.is_empty() {
            let tasks = s.tasks.take();
            self.execute(tasks);
        }
    }
}

/// The tasks one [`Executor::split`] hands out.
pub struct Split<'t> {
    tasks: TaskArena<'t>,
}

impl<'t> Split<'t> {
    /// Adds a task: it runs on whichever thread is idle, before `split` returns.
    #[inline]
    pub fn spawn(&mut self, task: impl FnOnce() + Send + 't) {
        self.tasks.push(task);
    }

    /// How many tasks are spawned so far.
    #[inline]
    pub fn len(&self) -> usize {
        self.tasks.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

/// The arena's unit: closures aligned up to 16 bytes are stored in place.
#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct Block([MaybeUninit<u8>; 16]);

const BLOCK: usize = size_of::<Block>();

/// Bytes of closures a split keeps on the stack before it allocates.
const INLINE: usize = 512;

/// Runs the closure stored at `p` (moving it out), or only drops it.
///
/// # Safety
/// `p` must hold an initialised `F`, not used again afterwards.
unsafe fn call<F: FnOnce()>(p: *mut u8, run: bool) {
    let p = p.cast::<F>();
    if run {
        // SAFETY: the caller hands over the `F` at `p`.
        let f = unsafe { p.read() };
        f();
    } else {
        // SAFETY: as above.
        unsafe { p.drop_in_place() };
    }
}

/// One closure: where it is, and the function that runs or drops it. While tasks are pushed
/// `at` is the offset into the arena (the buffer may still move); [`TaskArena::take`] turns it
/// into the address.
#[derive(Clone, Copy)]
struct Raw {
    at: *mut u8,
    call: unsafe fn(*mut u8, bool),
}

/// Closures of any types, `FnOnce() + Send + 't`, stored back to back: the first [`INLINE`]
/// bytes on the stack, the rest in one growable buffer (moved there whole once they do not fit:
/// closures are plain bytes until run).
///
/// Its entries are the very `Vec` [`take`](Self::take) hands to the executor: no second
/// allocation. Once taken, the arena must not move or grow; the closures belong to the
/// [`TaskRef`]s.
struct TaskArena<'t> {
    inline: [Block; INLINE / BLOCK],
    /// Empty while everything fits in `inline`.
    heap: Vec<Block>,
    used: usize,
    entries: Vec<Raw>,
    _tasks: PhantomData<dyn FnOnce() + Send + 't>,
}

impl<'t> TaskArena<'t> {
    fn new() -> Self {
        Self {
            inline: [Block([MaybeUninit::uninit(); BLOCK]); INLINE / BLOCK],
            heap: Vec::new(),
            used: 0,
            entries: Vec::new(),
            _tasks: PhantomData,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn base(&mut self) -> *mut u8 {
        if self.heap.is_empty() { self.inline.as_mut_ptr().cast() } else { self.heap.as_mut_ptr().cast() }
    }

    #[inline]
    fn push<F: FnOnce() + Send + 't>(&mut self, f: F) {
        if align_of::<F>() <= BLOCK {
            self.push_in_place(f);
        } else {
            // Over-aligned closures are rare: store a box of it instead.
            let boxed = Box::new(f);
            self.push_in_place(move || (*boxed)());
        }
    }

    #[inline]
    fn push_in_place<F: FnOnce() + Send + 't>(&mut self, f: F) {
        const { assert!(align_of::<F>() <= BLOCK) };
        let offset = self.used.next_multiple_of(align_of::<F>());
        let end = offset + size_of::<F>();
        let cap = if self.heap.is_empty() { INLINE } else { self.heap.len() * BLOCK };
        if end > cap {
            self.grow(end);
        }
        // SAFETY: `offset..end` is inside the storage and aligned for `F` (blocks are 16-aligned,
        // `align_of::<F>()` divides 16); nothing else lives there.
        unsafe { self.base().add(offset).cast::<F>().write(f) };
        self.used = end;
        if self.entries.capacity() == 0 {
            // One allocation for a typical split, not 4 -> 8 -> 16.
            self.entries.reserve_exact(16);
        }
        self.entries.push(Raw {
            at: core::ptr::without_provenance_mut(offset),
            call: call::<F>,
        });
    }

    /// Room for `end` bytes, in the heap.
    #[cold]
    fn grow(&mut self, end: usize) {
        let blocks = end.div_ceil(BLOCK).max(2 * (self.heap.len().max(INLINE / BLOCK)));
        if self.heap.is_empty() {
            self.heap.reserve_exact(blocks);
            self.heap.extend_from_slice(&self.inline);
        }
        self.heap.resize(blocks, Block([MaybeUninit::uninit(); BLOCK]));
    }

    /// One [`TaskRef`] per closure, in push order; the closures now belong to them.
    fn take(&mut self) -> Vec<TaskRef<'_>> {
        let base = self.base();
        let entries = core::mem::take(&mut self.entries);
        let mut entries = core::mem::ManuallyDrop::new(entries);
        let (ptr, len, cap) = (entries.as_mut_ptr(), entries.len(), entries.capacity());
        for i in 0..len {
            // SAFETY: `i < len`; the offset is inside the storage.
            unsafe {
                let e = &mut *ptr.add(i);
                e.at = base.add(e.at.addr());
            }
        }
        // SAFETY: `TaskRef` is a `repr(transparent)` `Raw`: same layout, same allocation.
        unsafe { Vec::from_raw_parts(ptr.cast::<TaskRef<'_>>(), len, cap) }
    }
}

impl Drop for TaskArena<'_> {
    fn drop(&mut self) {
        let base = self.base();
        for e in &self.entries {
            // SAFETY: never handed out (`take` empties `entries`), so every closure is still
            // here, dropped once.
            unsafe { (e.call)(base.add(e.at.addr()), false) };
        }
    }
}

/// One closure in a [`TaskArena`]: running it moves the closure out. Dropped without running,
/// the closure is leaked.
#[repr(transparent)]
struct TaskRef<'a> {
    raw: Raw,
    _borrow: PhantomData<&'a mut ()>,
}

// SAFETY: it owns a closure that is `Send` (required by `Split::spawn`).
unsafe impl Send for TaskRef<'_> {}

impl<'a> Execute<'a> for TaskRef<'a> {
    type Output = ();

    #[inline]
    fn execute(self) {
        // SAFETY: the closure at `at` was handed to this `TaskRef` alone, and runs once
        // (`execute` consumes it).
        unsafe { (self.raw.call)(self.raw.at, true) }
    }
}

#[cfg(test)]
mod tests {
    use super::{Execute, Executor, Split};
    use alloc::rc::Rc;
    use alloc::vec::Vec;
    use core::cell::Cell;
    use core::sync::atomic::{AtomicUsize, Ordering};

    /// Every task on the calling thread, in order.
    struct InOrder;

    impl Executor for InOrder {
        fn threads(&self) -> usize {
            1
        }

        fn execute<'x, 't, E: Execute<'t>>(&'x self, tasks: Vec<E>) -> Vec<E::Output> {
            tasks.into_iter().map(Execute::execute).collect()
        }
    }

    #[test]
    fn execute_in_order() {
        let base = 10;
        let out = InOrder.execute((0..4).map(|i| move || base + i).collect());
        assert_eq!(out, [10, 11, 12, 13]);
        let mut seen = Vec::new();
        InOrder.execute_ordered((0..3).map(|i| move || i * i).collect(), |x| seen.push(x));
        assert_eq!(seen, [0, 1, 4]);
    }

    #[test]
    fn split_runs_mixed_closures() {
        #[repr(align(64))]
        struct Wide(u64);

        let hits = AtomicUsize::new(0);
        let mut parts = [0u64; 3];
        let wide = Wide(5);
        InOrder.split(|s: &mut Split<'_>| {
            let [a, b, c] = &mut parts;
            s.spawn(|| *a = 1);
            s.spawn(|| ()); // zero-sized
            s.spawn(move || *b = wide.0); // over-aligned capture: boxed
            let big = [7u64; 40]; // larger than a block
            s.spawn(move || *c = big.iter().sum());
            for _ in 0..100 {
                s.spawn(|| {
                    hits.fetch_add(1, Ordering::Relaxed);
                });
            }
            assert_eq!(s.len(), 104);
        });
        assert_eq!(parts, [1, 5, 280]);
        assert_eq!(hits.load(Ordering::Relaxed), 100);
    }

    /// Tasks never handed out (e.g. the split body panicked) are dropped with the arena.
    #[test]
    fn unrun_tasks_are_dropped() {
        /// `Rc` is not `Send`; this test stays on one thread.
        struct SendAnyway<T>(T);
        // SAFETY: test only, single thread.
        unsafe impl<T> Send for SendAnyway<T> {}

        struct Counted(Rc<Cell<u32>>);
        impl Drop for Counted {
            fn drop(&mut self) {
                self.0.set(self.0.get() + 1);
            }
        }

        let drops = Rc::new(Cell::new(0));
        {
            let mut arena = super::TaskArena::new();
            for _ in 0..3 {
                let c = SendAnyway(Counted(drops.clone()));
                arena.push(move || drop(c));
            }
        }
        assert_eq!(drops.get(), 3);
    }
}
