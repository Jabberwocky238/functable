//! The executors: [`SingleThreadExecutor`], every task on the calling thread, and
//! [`MultiThreadExecutor`] (`std`), a lock-free pool of OS threads. Both honour dependencies
//! ([`Execute::depend`]) through the same [`Graph`].

use alloc::vec::Vec;

use crate::graph::Graph;
use crate::{BoxExecute, Execute, Executor};

#[cfg(feature = "std")]
pub use multi::MultiThreadExecutor;

const CYCLE: &str = "tasks of the batch wait for each other in a cycle";

/// Runs each task on the calling thread, in task order, except that one with dependencies runs
/// once the last of them is done.
///
/// # Panics
/// As a task does. Also if a task waits for a place the batch does not have (nothing has run
/// then), or if tasks wait for each other in a cycle (everything else has run).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SingleThreadExecutor;

impl Executor for SingleThreadExecutor {
    #[inline]
    fn threads(&self) -> usize {
        1
    }

    fn execute<'x, 't, E: Execute<'t>>(&'x self, tasks: Vec<E>) -> Vec<E::Output> {
        let mut out = Vec::with_capacity(tasks.len());
        self.execute_ordered(tasks, |o| out.push(o));
        out
    }

    /// Each output goes to `each` as soon as it and every earlier one are there.
    fn execute_ordered<'x, 't, E: Execute<'t>, F: FnMut(E::Output)>(&'x self, mut tasks: Vec<E>, each: F) {
        let (graph, works) = Graph::of(&mut tasks);
        in_order(tasks, works, graph, each);
    }
}

/// Runs a batch, already asked for its dependencies, on this thread.
fn in_order<'t, E: Execute<'t>>(tasks: Vec<E>, works: Vec<BoxExecute<'t>>, mut graph: Graph, mut each: impl FnMut(E::Output)) {
    if graph.is_empty() {
        return tasks.into_iter().map(Execute::execute).for_each(each);
    }
    let n = tasks.len();
    let mut tasks: Vec<_> = tasks.into_iter().map(Some).collect();
    let mut works: Vec<_> = works.into_iter().map(Some).collect();
    let mut outputs: Vec<_> = tasks.iter().map(|_| None).collect();
    let mut delivered = 0;
    let mut ready = Vec::new();
    for start in (n..n + works.len()).chain(0..n) {
        if graph.is_free(start) {
            ready.push(start);
        }
        while let Some(at) = ready.pop() {
            // Taken already: it ran when its last dependency was done.
            if at < n {
                let Some(task) = tasks[at].take() else { continue };
                outputs[at] = Some(task.execute());
                while let Some(out) = outputs.get_mut(delivered).and_then(Option::take) {
                    each(out);
                    delivered += 1;
                }
            } else {
                let Some(work) = works[at - n].take() else { continue };
                work.execute();
            }
            graph.done(at, |node| ready.push(node));
        }
    }
    assert!(delivered == n, "{CYCLE}");
}

/// The pool.
///
/// Calls nest: a task may execute again, so work splits into smaller tasks as deep as it likes.
/// Every call in flight is a *batch* listed in a fixed table; a thread with nothing to do takes a
/// ready task of any listed batch. The caller of a batch takes its own tasks first, then helps the
/// other batches until its own are done, so a nested call never idles a worker.
///
/// Nothing locks or spins: tasks are taken and batches listed with compare-and-swap, and threads
/// sleep and wake with `park` / `unpark`. A call returns once all its tasks are done, so tasks may
/// borrow anything that outlives the call. It need not wait for threads that merely look at its
/// place in the table: they touch a batch only after taking one of its tasks, and a ticket that
/// names the batch lets them take none of a batch that is gone.
///
/// Dependencies: a task that is done counts its waiters down. Of those that reach zero, its thread
/// goes on with one and offers the others to everyone, so a chain stays on one thread.
#[cfg(feature = "std")]
mod multi {
    extern crate std;

    use alloc::boxed::Box;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::any::Any;
    use core::cell::UnsafeCell;
    use core::num::NonZeroUsize;
    use core::ptr::{self, NonNull};
    use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::thread::{JoinHandle, Thread};

    use super::{CYCLE, in_order};
    use crate::graph::{Graph, NONE};
    use crate::{BoxExecute, Execute, Executor, FnSet, FnSetOf, Thin, This, Threads, Virtual};

    /// A task's panic, carried to the caller.
    type Panic = Box<dyn Any + Send>;

    /// A thread pool. `n` workers: `n - 1` pool threads, started once, and whichever thread calls.
    /// Calls nest (a task may [`execute`](Executor::execute) more tasks); each worker takes the
    /// next ready task, so uneven tasks spread over them.
    ///
    /// # Panics
    /// With the first panic a task raised, once no task of the batch runs any more. The tasks that
    /// waited for the one that panicked are not run; whether the others are depends on how many
    /// threads took part. Dependencies panic as with
    /// [`SingleThreadExecutor`](crate::SingleThreadExecutor).
    pub struct MultiThreadExecutor {
        shared: Arc<Shared>,
        pool: Vec<JoinHandle<()>>,
    }

    /// Stack of a pool thread. Large, as tasks may recurse deeply (compiler passes do) and 2 MiB
    /// overflows; only address space is taken.
    const POOL_STACK: usize = 256 << 20;

    impl Default for MultiThreadExecutor {
        /// The configured worker count: `FUNCTABLE_THREADS` at build time, else one per CPU.
        fn default() -> Self {
            match option_env!("FUNCTABLE_THREADS").and_then(|n| n.parse().ok()).and_then(NonZeroUsize::new) {
                Some(n) => Self::from(n),
                None => Self::from(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)),
            }
        }
    }

    impl From<NonZeroUsize> for MultiThreadExecutor {
        /// Starts `n - 1` pool threads, or as many as the system allows: with none, the caller of a
        /// batch runs it alone.
        fn from(n: NonZeroUsize) -> Self {
            let shared = Arc::new(Shared::default());
            let pool = (1..n.get())
                .map_while(|_| {
                    let shared = Arc::clone(&shared);
                    std::thread::Builder::new().stack_size(POOL_STACK).spawn(move || shared.serve()).ok()
                })
                .collect();
            Self { shared, pool }
        }
    }

    impl MultiThreadExecutor {
        /// A place in the table for a batch worth sharing; `None` if the caller is to run it alone.
        fn place(&self, tasks: usize, graph: &Graph) -> Option<&Entry> {
            let nodes = graph.len().max(tasks);
            if self.pool.is_empty() || nodes <= 1 || u32::try_from(nodes).is_err() {
                return None;
            }
            self.shared.entries.iter().find(|e| e.taken.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok())
        }
    }

    impl Executor for MultiThreadExecutor {
        /// The pool and the calling thread.
        #[inline]
        fn threads(&self) -> usize {
            self.pool.len() + 1
        }

        fn execute<'x, 't, E: Execute<'t>>(&'x self, mut tasks: Vec<E>) -> Vec<E::Output> {
            let (graph, works) = Graph::of(&mut tasks);
            let Some(entry) = self.place(tasks.len(), &graph) else {
                let mut out = Vec::with_capacity(tasks.len());
                in_order(tasks, works, graph, |o| out.push(o));
                return out;
            };
            let batch = Virtual::new(Batch::new(tasks, works, graph, entry, &self.pool, false));
            drop(Listed::new(&self.shared, &batch));
            batch.into_inner().outputs()
        }

        /// Each output goes to `each` as soon as it and every earlier one are there; the caller
        /// helps with tasks while the next one in order still runs, so no task may wait for `each`.
        fn execute_ordered<'x, 't, E: Execute<'t>, F: FnMut(E::Output)>(&'x self, mut tasks: Vec<E>, mut each: F) {
            let (graph, works) = Graph::of(&mut tasks);
            let Some(entry) = self.place(tasks.len(), &graph) else { return in_order(tasks, works, graph, each) };
            let batch = Virtual::new(Batch::new(tasks, works, graph, entry, &self.pool, true));
            // Dropped, even if `each` panics, it waits for every task and unlists the batch.
            let listed = Listed::new(&self.shared, &batch);
            let batch = batch.value();
            'outputs: for slot in &batch.tasks {
                while !slot.done.load(Ordering::Acquire) {
                    // All that can run has: this one is in a cycle.
                    if batch.done() && !slot.done.load(Ordering::Acquire) {
                        break 'outputs;
                    }
                    if !entry.help() && !self.shared.help() {
                        std::thread::park();
                    }
                }
                // No output: it panicked, or was not run as something it waited for did.
                let Some(out) = slot.take() else { break };
                each(out);
            }
            drop(listed);
            batch.check();
        }
    }

    impl Drop for MultiThreadExecutor {
        fn drop(&mut self) {
            self.shared.quit.store(true, Ordering::Release);
            for t in self.pool.drain(..) {
                t.thread().unpark();
                // A pool thread never panics: a task's panic is caught and resumed in its caller.
                let _ = t.join();
            }
        }
    }

    /// How many batches may be in flight at once; a call past that runs its tasks alone.
    const ENTRIES: usize = 64;

    /// What the pool threads and every caller share: the batches in flight.
    struct Shared {
        entries: Box<[Entry]>,
        quit: AtomicBool,
    }

    impl Default for Shared {
        fn default() -> Self {
            Self { entries: (0..ENTRIES).map(|_| Entry::default()).collect(), quit: AtomicBool::new(false) }
        }
    }

    impl Shared {
        /// Takes and runs a ready task of any listed batch; `false` when there is none.
        fn help(&self) -> bool {
            self.entries.iter().any(Entry::help)
        }

        /// A pool thread: helps while there is work, sleeps when there is none, until told to quit.
        fn serve(&self) {
            while !self.quit.load(Ordering::Acquire) {
                if !self.help() {
                    std::thread::park();
                }
            }
        }
    }

    /// One place in the table. It outlives every batch listed in it, so any thread may look at it
    /// at any time.
    #[derive(Default)]
    struct Entry {
        /// A caller has it.
        taken: AtomicBool,
        /// Which batch (upper half: how many were listed here so far) and how many of its tasks are
        /// ready and untaken (lower half). Taking a task is a compare-and-swap of the whole, so it
        /// succeeds only while the batch it was read for is the one listed.
        ticket: AtomicU64,
        /// The batch, a [`Thin`] of [`BatchFns`].
        batch: AtomicPtr<()>,
    }

    impl Entry {
        /// The untaken tasks in a ticket.
        const LEFT: u64 = u32::MAX as u64;

        /// Takes and runs one task of the batch listed here; `false` when none is ready.
        fn help(&self) -> bool {
            let mut ticket = self.ticket.load(Ordering::Acquire);
            loop {
                let left = ticket & Self::LEFT;
                if left == 0 {
                    return false;
                }
                let batch = self.batch.load(Ordering::Acquire);
                match self.ticket.compare_exchange_weak(ticket, ticket - 1, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => {
                        // SAFETY: the ticket was still the one read before `batch`, so `batch` is
                        // the batch it counts: `Listed::new` stores the pointer before the ticket,
                        // and another only once every task of this one is done. The task just taken
                        // is not, which keeps the batch alive.
                        unsafe {
                            let (fns, this) = Thin::<BatchFns>::from_raw(NonNull::new_unchecked(batch)).parts();
                            (fns.run)(this, left as usize);
                        }
                        return true;
                    }
                    Err(now) => ticket = now,
                }
            }
        }
    }

    /// What the table knows of a batch, whatever its tasks' type.
    #[derive(Clone, Copy)]
    struct BatchFns {
        /// [`Batch::run`].
        run: unsafe fn(This<'_>, usize),
    }

    impl FnSet for BatchFns {
        type Threads = Threads<false, true>;
    }

    impl<'t, E: Execute<'t>> FnSetOf<Batch<'_, 't, E>> for BatchFns {
        const VTABLE: &'static Self = &Self { run: Batch::<'_, 't, E>::run };
    }

    /// A batch while it is listed. Dropped, even while unwinding, it waits for the batch's tasks:
    /// the caller takes its own ready ones first, then helps any listed batch (or sleeps, until the
    /// last task done wakes it) while its own still run elsewhere; then it gives the entry back.
    struct Listed<'s, 'b, 't, E: Execute<'t>> {
        shared: &'s Shared,
        batch: &'b Batch<'b, 't, E>,
    }

    impl<'s, 'b, 't, E: Execute<'t>> Listed<'s, 'b, 't, E> {
        fn new(shared: &'s Shared, batch: &'b Virtual<'_, BatchFns, Batch<'b, 't, E>>) -> Self {
            let entry = batch.value().entry;
            entry.batch.store(batch.thin().into_raw().as_ptr(), Ordering::Release);
            // Only who has the entry gives it a new ticket, and the last one has no task left to take.
            let listed = (entry.ticket.load(Ordering::Relaxed) >> 32).wrapping_add(1);
            let batch = batch.value();
            entry.ticket.store(listed << 32 | batch.live.load(Ordering::Relaxed) as u64, Ordering::Release);
            batch.wake_pool();
            Self { shared, batch }
        }
    }

    impl<'t, E: Execute<'t>> Drop for Listed<'_, '_, 't, E> {
        fn drop(&mut self) {
            while self.batch.entry.help() {}
            while !self.batch.done() {
                if !self.shared.help() {
                    std::thread::park();
                }
            }
            self.batch.entry.taken.store(false, Ordering::Release);
        }
    }

    /// One call's tasks, on the caller's stack.
    struct Batch<'b, 't, E: Execute<'t>> {
        tasks: Vec<Slot<'t, E>>,
        works: Vec<Slot<'t, BoxExecute<'t>>>,
        /// Who waits for whom; empty if nobody does.
        graph: Graph,
        ready: Ready,
        /// Tasks ready or running. Zero: all that can run has, and nobody touches the batch.
        live: AtomicUsize,
        entry: &'b Entry,
        pool: &'b [JoinHandle<()>],
        /// Woken when the last task is done, and when there is something to help with or, if
        /// `ordered`, to deliver.
        caller: Thread,
        /// The caller streams outputs in order ([`Executor::execute_ordered`]).
        ordered: bool,
        /// The first panic a task raised (`Box<Panic>` raw, or null).
        panic: AtomicPtr<Panic>,
    }

    impl<'b, 't, E: Execute<'t>> Batch<'b, 't, E> {
        fn new(tasks: Vec<E>, works: Vec<BoxExecute<'t>>, mut graph: Graph, entry: &'b Entry, pool: &'b [JoinHandle<()>], ordered: bool) -> Self {
            let (ready, live) = if graph.is_empty() { (Ready::default(), tasks.len()) } else { Ready::of(&mut graph, tasks.len()) };
            Self {
                tasks: tasks.into_iter().map(Slot::from).collect(),
                works: works.into_iter().map(Slot::from).collect(),
                graph,
                ready,
                live: AtomicUsize::new(live),
                entry,
                pool,
                caller: std::thread::current(),
                ordered,
                panic: AtomicPtr::new(ptr::null_mut()),
            }
        }

        /// Runs a task just taken, when `left` were ready, and then what it makes ready, one after
        /// the other. The last task done wakes the caller.
        ///
        /// # Safety
        /// `this` is a live `Batch<'b, 't, E>`, and the ticket was counted down for this call.
        unsafe fn run(this: This<'_>, left: usize) {
            let this = this.addr().cast::<Self>();
            {
                // SAFETY: alive as long as the task taken is not done.
                let batch = unsafe { &*this };
                let mut next = Some(if batch.graph.is_empty() { batch.tasks.len() - left } else { batch.ready.pop() });
                while let Some(at) = next {
                    next = batch.step(at);
                }
            }
            // SAFETY: as above. Once `live` is counted down the batch may be gone, so no reference
            // to the whole of it is held, and the last task takes the caller's handle out before.
            unsafe {
                let live = &(*this).live;
                let mut n = live.load(Ordering::Acquire);
                loop {
                    let caller = (n == 1).then(|| (*this).caller.clone());
                    match live.compare_exchange_weak(n, n - 1, Ordering::AcqRel, Ordering::Acquire) {
                        Ok(_) => {
                            if let Some(caller) = caller {
                                caller.unpark();
                            }
                            return;
                        }
                        Err(now) => n = now,
                    }
                }
            }
        }

        /// Runs the task `at`. Of those that waited only for it, gives one, to be run in its stead
        /// (so `live` stays), and offers the others.
        fn step(&self, at: usize) -> Option<usize> {
            let ran = !self.graph.failed(at)
                && match catch_unwind(AssertUnwindSafe(|| match self.tasks.get(at) {
                    Some(task) => task.run(),
                    None => self.works[at - self.tasks.len()].run(),
                })) {
                    Ok(()) => true,
                    Err(p) => {
                        self.keep(p);
                        false
                    }
                };
            if let Some(task) = self.tasks.get(at) {
                task.done.store(true, Ordering::Release);
                if self.ordered {
                    self.caller.unpark();
                }
            }
            let (mut next, mut offered) = (None, 0);
            self.graph.done_shared(at, ran, |node| {
                if next.is_none() {
                    next = Some(node);
                } else {
                    self.ready.push(node);
                    offered += 1;
                }
            });
            if offered > 0 {
                // In this order: a task must be counted before anybody can finish it.
                self.live.fetch_add(offered, Ordering::Relaxed);
                self.entry.ticket.fetch_add(offered as u64, Ordering::AcqRel);
                self.wake_pool();
                self.caller.unpark();
            }
            next
        }

        fn wake_pool(&self) {
            for t in self.pool {
                t.thread().unpark();
            }
        }

        fn done(&self) -> bool {
            self.live.load(Ordering::Acquire) == 0
        }

        /// Keeps `p` unless a panic is kept already.
        fn keep(&self, p: Panic) {
            let p = Box::into_raw(Box::new(p));
            if self.panic.compare_exchange(ptr::null_mut(), p, Ordering::AcqRel, Ordering::Acquire).is_err() {
                // SAFETY: `p` came from `Box::into_raw` just above and was never shared.
                drop(unsafe { Box::from_raw(p) });
            }
        }

        /// The outputs in task order. Every task is done.
        fn outputs(self) -> Vec<E::Output> {
            self.check();
            self.tasks.into_iter().map(Slot::output).collect()
        }

        /// Resumes the first panic a task raised, if any, and panics if some task could not run.
        /// Every task is done.
        fn check(&self) {
            let p = self.panic.swap(ptr::null_mut(), Ordering::Acquire);
            if !p.is_null() {
                // SAFETY: a non-null `panic` came from `Box::into_raw` in `keep`; the swap took it.
                resume_unwind(*unsafe { Box::from_raw(p) });
            }
            assert!(self.graph.is_empty() || self.tasks.iter().all(|t| t.done.load(Ordering::Acquire)), "{CYCLE}");
        }
    }

    /// The ready tasks of a batch with dependencies: a stack linked by place. A task is pushed once
    /// at most, so a place on top cannot be a different push of it.
    struct Ready {
        top: AtomicU32,
        below: Vec<AtomicU32>,
    }

    impl Default for Ready {
        fn default() -> Self {
            Self { top: AtomicU32::new(NONE), below: Vec::new() }
        }
    }

    impl Ready {
        /// Those that wait for nothing, the works first, and how many.
        fn of(graph: &mut Graph, tasks: usize) -> (Self, usize) {
            let ready = Self { below: (0..graph.len()).map(|_| AtomicU32::new(NONE)).collect(), ..Self::default() };
            let free = (0..tasks).rev().chain((tasks..graph.len()).rev()).filter(|&at| graph.is_free(at));
            let n = free.map(|at| ready.push(at)).count();
            (ready, n)
        }

        fn push(&self, at: usize) {
            #[allow(clippy::cast_possible_truncation)] // the graph's places are `u32`
            let node = at as u32;
            let mut top = self.top.load(Ordering::Relaxed);
            loop {
                self.below[at].store(top, Ordering::Relaxed);
                match self.top.compare_exchange_weak(top, node, Ordering::AcqRel, Ordering::Relaxed) {
                    Ok(_) => return,
                    Err(now) => top = now,
                }
            }
        }

        /// Takes one. The caller counted the ticket down, and it counts tasks pushed before, so
        /// there is one.
        fn pop(&self) -> usize {
            let mut top = self.top.load(Ordering::Acquire);
            loop {
                let below = self.below[top as usize].load(Ordering::Relaxed);
                match self.top.compare_exchange_weak(top, below, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => return top as usize,
                    Err(now) => top = now,
                }
            }
        }
    }

    /// A task until a worker runs it, then its output. Each slot is handed to one worker; `done` is
    /// set (release) once that worker no longer touches the cell.
    struct Slot<'t, E: Execute<'t>> {
        stage: UnsafeCell<Stage<'t, E>>,
        done: AtomicBool,
    }

    enum Stage<'t, E: Execute<'t>> {
        Task(E),
        Running,
        Done(E::Output),
    }

    // SAFETY: a slot is touched only by the one worker its place was handed to, and read back by
    // the caller only after its `done` flag (acquire) or after every task is done; the task and its
    // output are `Send`.
    unsafe impl<'t, E: Execute<'t>> Sync for Slot<'t, E> {}

    impl<'t, E: Execute<'t>> From<E> for Slot<'t, E> {
        #[inline]
        fn from(task: E) -> Self {
            Self { stage: UnsafeCell::new(Stage::Task(task)), done: AtomicBool::new(false) }
        }
    }

    impl<'t, E: Execute<'t>> Slot<'t, E> {
        /// Runs the task in place of its output. Only the worker the slot was handed to calls it.
        fn run(&self) {
            // SAFETY: see `Slot`: no other reference to the cell exists while this one does.
            let stage = unsafe { &mut *self.stage.get() };
            let Stage::Task(task) = core::mem::replace(stage, Stage::Running) else { unreachable!("each task is taken once") };
            *stage = Stage::Done(task.execute());
        }

        /// Takes the output out of a done slot; `None` if its task did not run to the end. Only the
        /// caller, after `done` (acquire), calls it.
        fn take(&self) -> Option<E::Output> {
            // SAFETY: `done` is set, so the worker is finished with the cell; only the caller is here.
            let stage = unsafe { &mut *self.stage.get() };
            match core::mem::replace(stage, Stage::Running) {
                Stage::Done(o) => Some(o),
                _ => None,
            }
        }

        fn output(self) -> E::Output {
            match self.stage.into_inner() {
                Stage::Done(o) => o,
                _ => unreachable!("every task ran"),
            }
        }
    }
}
