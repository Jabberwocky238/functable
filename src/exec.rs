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
use core::ptr::NonNull;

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

/// Runs the closure stored at `p`, moving it out.
///
/// # Safety
/// `p` must hold an initialised `F`, not used again afterwards.
unsafe fn run<F: FnOnce()>(p: NonNull<u8>) {
    // SAFETY: the caller hands over the `F` at `p`.
    let f = unsafe { p.cast::<F>().read() };
    f();
}

/// Drops the closure stored at `p` without running it.
///
/// # Safety
/// As for [`run`].
unsafe fn drop_task<F>(p: NonNull<u8>) {
    // SAFETY: as for `run`.
    unsafe { p.cast::<F>().drop_in_place() };
}

/// Where a task sits in the arena, and how to run or drop it.
struct Entry {
    offset: usize,
    run: unsafe fn(NonNull<u8>),
    drop: unsafe fn(NonNull<u8>),
}

/// Closures of any types, `FnOnce() + Send + 't`, stored back to back in one growable buffer.
///
/// The buffer may move while tasks are pushed (closures are plain bytes until run); once
/// [`take`](Self::take) hands out the [`TaskRef`]s it no longer moves, and the closures belong to
/// them.
struct TaskArena<'t> {
    buf: Vec<Block>,
    used: usize,
    entries: Vec<Entry>,
    /// The closures have been handed out: do not drop them here.
    taken: bool,
    _tasks: PhantomData<dyn FnOnce() + Send + 't>,
}

impl<'t> TaskArena<'t> {
    fn new() -> Self {
        Self {
            buf: Vec::new(),
            used: 0,
            entries: Vec::new(),
            taken: false,
            _tasks: PhantomData,
        }
    }

    fn len(&self) -> usize {
        self.entries.len()
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn push<F: FnOnce() + Send + 't>(&mut self, f: F) {
        if align_of::<F>() <= BLOCK {
            self.push_in_place(f);
        } else {
            // Over-aligned closures are rare: store a box of it instead.
            let boxed = Box::new(f);
            self.push_in_place(move || (*boxed)());
        }
    }

    fn push_in_place<F: FnOnce() + Send + 't>(&mut self, f: F) {
        const { assert!(align_of::<F>() <= BLOCK) };
        let offset = self.used.next_multiple_of(align_of::<F>());
        let end = offset + size_of::<F>();
        let blocks = end.div_ceil(BLOCK);
        if blocks > self.buf.len() {
            let more = blocks.max(self.buf.len() * 2) - self.buf.len();
            self.buf.resize(self.buf.len() + more, Block([MaybeUninit::uninit(); BLOCK]));
        }
        // SAFETY: `offset..end` is inside the buffer and aligned for `F` (blocks are 16-aligned,
        // `align_of::<F>()` divides 16); nothing else lives there.
        unsafe {
            let base = NonNull::new_unchecked(self.buf.as_mut_ptr().cast::<u8>());
            base.add(offset).cast::<F>().write(f);
        }
        self.used = end;
        self.entries.push(Entry {
            offset,
            run: run::<F>,
            drop: drop_task::<F>,
        });
    }

    /// One [`TaskRef`] per closure, in push order; the closures now belong to them.
    fn take(&mut self) -> Vec<TaskRef<'_>> {
        self.taken = true;
        let base = NonNull::new(self.buf.as_mut_ptr().cast::<u8>()).expect("Vec pointer is never null");
        self.entries
            .iter()
            .map(|e| TaskRef {
                // SAFETY: the entry's offset is inside the buffer.
                ptr: unsafe { base.add(e.offset) },
                run: e.run,
                _borrow: PhantomData,
            })
            .collect()
    }
}

impl Drop for TaskArena<'_> {
    fn drop(&mut self) {
        if self.taken {
            return;
        }
        let Some(base) = NonNull::new(self.buf.as_mut_ptr().cast::<u8>()) else { return };
        for e in &self.entries {
            // SAFETY: never handed out, so every closure is still here, dropped once.
            unsafe { (e.drop)(base.add(e.offset)) };
        }
    }
}

/// One closure in a [`TaskArena`]: running it moves the closure out. Dropped without running,
/// the closure is leaked.
struct TaskRef<'a> {
    ptr: NonNull<u8>,
    run: unsafe fn(NonNull<u8>),
    _borrow: PhantomData<&'a mut ()>,
}

// SAFETY: it owns a closure that is `Send` (required by `Split::spawn`).
unsafe impl Send for TaskRef<'_> {}

impl<'a> Execute<'a> for TaskRef<'a> {
    type Output = ();

    #[inline]
    fn execute(self) {
        // SAFETY: the closure at `ptr` was handed to this `TaskRef` alone, and runs once
        // (`execute` consumes it).
        unsafe { (self.run)(self.ptr) }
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
