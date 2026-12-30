//! [`Scope`]: tasks, each a word of state and a function pointer with its closure.

extern crate std;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::mem::{MaybeUninit, align_of, offset_of, size_of};
use core::ptr::{self, NonNull};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::thread::Thread;

use crate::{Executable, FnSet, FnSetOf, ThisMut, Threads};
use crate::batch::IN_BATCH;
use crate::blocks::Blocks;
use crate::board::{BITS, Block, Board};

/// A task's panic, carried to the caller.
type Panic = Box<dyn Any + Send>;

/// What runs a task stored as a `T`: a table of one function, kept by value.
#[derive(Clone, Copy)]
#[repr(C)]
struct TaskFns {
    /// Runs the task at the pointer (moving it out), or only drops it.
    call: unsafe fn(ThisMut<'_>, bool),
}

impl FnSet for TaskFns {
    type Threads = Threads<true, false>;
}

impl<E: Executable> FnSetOf<E> for TaskFns {
    const VTABLE: &'static Self = &Self { call: call::<E> };
}

/// # Safety
/// `this` is an `E`, which is not used again.
unsafe fn call<E: Executable>(this: ThisMut<'_>, run: bool) {
    // SAFETY: as the caller promises.
    let task = unsafe { ptr::from_mut(this.cast::<E>()).read() };
    if run {
        task.execute();
    }
}

/// A task too large for [`Data`].
struct Boxed<E>(Box<E>);

impl<E: Executable> Executable for Boxed<E> {
    fn execute(self) {
        (*self.0).execute();
    }
}

/// The data of an entry, all it has room for: the task itself, or a box of it.
type Data = MaybeUninit<[u64; 6]>;

/// A task as it is kept, with the function that runs it.
#[repr(C)]
pub(crate) struct Stored {
    fns: TaskFns,
    data: Data,
}

impl Stored {
    pub(crate) fn new<E: Executable>(task: E) -> Self {
        let mut stored = MaybeUninit::uninit();
        // SAFETY: `put` writes the function; the data may be uninitialised.
        unsafe {
            Self::put(stored.as_mut_ptr(), task);
            stored.assume_init()
        }
    }

    /// Writes a task to `at`, and no more bytes than it has.
    ///
    /// # Safety
    /// `at` may be written.
    #[inline]
    unsafe fn put<E: Executable>(at: *mut Self, task: E) {
        #[inline]
        unsafe fn keep<E: Executable>(at: *mut Stored, task: E) {
            // SAFETY: called only with what fits, in size and alignment.
            unsafe {
                (&raw mut (*at).fns).write(<TaskFns as FnSetOf<E>>::OF);
                (&raw mut (*at).data).cast::<E>().write(task);
            }
        }
        // SAFETY: as the caller promises.
        unsafe {
            if size_of::<E>() <= size_of::<Data>() && align_of::<E>() <= align_of::<Data>() {
                keep(at, task);
            } else {
                keep(at, Boxed(Box::new(task)));
            }
        }
    }

    /// Runs the task, or only drops it.
    ///
    /// # Safety
    /// `at` is a task, not used again, and what it borrows is alive.
    #[inline]
    pub(crate) unsafe fn call(at: *mut Self, run: bool) {
        // SAFETY: the data is what `keep` wrote for this function.
        unsafe { ((*at).fns.call)(ThisMut::from_ptr(NonNull::new_unchecked((&raw mut (*at).data).cast())), run) };
    }
}

/// One task: an entry of the table, always 64 bytes, a cache line of its own: state (8), function (8),
/// data (48).
#[repr(C, align(64))]
pub(crate) struct Task {
    /// | bits | |
    /// |---|---|
    /// | 0 – 31 | the last one added to the list of those that wait for this task: a number for [`Scope::link`], plus 1; 0 is none |
    /// | 32 – 60 | how many tasks this one still waits for |
    /// | 61 | added: others may wait for it |
    /// | 62 | failed: this task, or one it waited for, panicked |
    /// | 63 | done: nobody can wait for it any more |
    state: AtomicU64,
    stored: UnsafeCell<MaybeUninit<Stored>>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<Task>() == 64 && offset_of!(Task, state) == 0 && offset_of!(Task, stored) == 8);
    assert!(offset_of!(Stored, fns) == 0 && offset_of!(Stored, data) == 8);
};

impl Default for Task {
    fn default() -> Self {
        Self { state: AtomicU64::new(0), stored: UnsafeCell::new(MaybeUninit::uninit()) }
    }
}

impl Task {
    /// For the next scope. The task is done.
    pub(crate) fn clear(&self) {
        self.state.store(0, Ordering::Relaxed);
    }
}

/// Links below this number are those the tasks have, one each.
const OWN: u32 = IN_BATCH;

const WAIT: u64 = 1 << 32;
/// All bits of the count.
const WAITS: u64 = ADDED - WAIT;
const ADDED: u64 = 1 << 61;
const FAILED: u64 = 1 << 62;
const DONE: u64 = 1 << 63;

/// The low half of a word.
#[allow(clippy::cast_possible_truncation)]
const fn low(word: u64) -> u32 {
    word as u32
}

/// The tasks of one [`Executor::scope`](crate::Executor::scope).
///
/// `'s` is the scope itself: its tasks may borrow it, to add tasks. `'t` is what they borrow from
/// outside, not from the closure:
///
/// ```compile_fail,E0373
/// use functable::{Executor, SingleThreadExecutor};
/// SingleThreadExecutor.scope(|e| {
///     let gone = 1;
///     e.execute(|| assert_eq!(gone, 1), None); // may run after the closure returned
/// });
/// ```
pub struct Scope<'s, 't: 's> {
    board: &'s Board,
    /// Its blocks of the board, by task number; null until there is a task.
    blocks: Blocks<AtomicPtr<Block>>,
    /// Links for tasks that wait for more than one: see [`link`](Self::link).
    links: Blocks<AtomicU64>,
    /// How many of these there are.
    linked: AtomicUsize,
    /// The calling thread, once it had nothing to do.
    caller: UnsafeCell<Option<Thread>>,
    /// The caller is about to sleep.
    asleep: AtomicBool,
    /// The first panic a task raised (`Box<Panic>` raw, or null).
    panic: AtomicPtr<Panic>,
    /// How many tasks were added: the number of the next one.
    added: Apart<AtomicUsize>,
    /// How many are done, and [`CALLER`]. Once the caller sees that all are, nobody else touches the
    /// scope any more.
    done: Apart<AtomicUsize>,
    /// Neither lifetime may be shortened or stretched.
    _exact: PhantomData<(&'s mut &'s (), &'t mut &'t ())>,
}

/// The caller has left its handle, and is to be woken when all is done.
const CALLER: usize = 1 << (usize::BITS - 1);

/// On cache lines of its own: written by other threads than what is beside it.
#[repr(align(128))]
struct Apart<T>(T);

// SAFETY: `caller` is written before the bit in `done` and `asleep` say so. A task's cells are written by the thread that adds it, before it is offered, and read by
// the one that takes it; tasks are `Send`. The rest is atomic or never changes.
unsafe impl Sync for Scope<'_, '_> {}

impl<'s> Scope<'s, '_> {
    /// Adds a task, or a whole [`ExecBatch`](crate::ExecBatch), to run after the tasks `depend`, and
    /// gives its number (that of the first), for later tasks to depend on. It may start at once, on
    /// any thread. Tasks may add tasks too; nobody waits for those they added.
    ///
    /// # Panics
    /// If it depends on a number no task has yet.
    pub fn execute<E: Executable + 's>(&'s self, task: E, depend: Option<Vec<u32>>) -> u32 {
        let depend = depend.unwrap_or_default();
        for &on in &depend {
            self.check(on);
        }
        task.enter(self, &depend)
    }

    /// One task. Those it depends on are there.
    pub(crate) fn add<E: Executable + 's>(&'s self, task: E, depend: &[u32]) -> u32 {
        let id = self.number(1);
        let block = self.block_or_new(id);
        let this = &block.tasks[id as usize % BITS];
        // SAFETY: nobody else touches the cell before the task is offered, below.
        unsafe { Stored::put((*this.stored.get()).as_mut_ptr(), task) };
        let mut free = true;
        if depend.is_empty() {
            this.state.store(ADDED, Ordering::Release);
        } else {
            // One more than there are, until all are known.
            this.state.store(ADDED | WAIT, Ordering::Release);
            let mut own = true;
            for &on in depend {
                self.wait(id, on, &mut own);
            }
            free = this.state.fetch_sub(WAIT, Ordering::AcqRel) & WAITS == WAIT;
        }
        if free {
            block.offer(1 << (id as usize % BITS));
            self.offered();
        }
        id
    }

    /// A batch: its tasks, who waits for whom among them, who for which task of the scope, and which
    /// all of them wait for. Those of the scope are there.
    ///
    /// # Safety
    /// The tasks live for `'s`, and nobody else runs or drops them. `waits` is in the order of who
    /// waits, always for an earlier one.
    pub(crate) unsafe fn add_all(&'s self, tasks: Vec<Stored>, waits: &[(u32, u32)], outside: &[(u32, u32)], depend: &[u32]) -> u32 {
        let n = tasks.len();
        if n == 0 {
            return low(self.added.0.load(Ordering::Relaxed) as u64);
        }
        let first = self.number(n);
        let numbers = move || first..first + low(n as u64);
        // Only those that wait for none of the batch need to wait for `depend`. They hold until the
        // whole batch is in place, and with them the others.
        let holds = !(depend.is_empty() && outside.is_empty());
        let mut left = waits;
        let mut free: Vec<(&Block, u32, u64)> = Vec::with_capacity(n.div_ceil(BITS) + 1);
        for (id, task) in numbers().zip(tasks) {
            let count = left.iter().take_while(|w| w.0 == id - first).count();
            left = &left[count..];
            if free.is_empty() || id % 64 == 0 {
                free.push((self.block_or_new(id), id - id % 64, 0));
            }
            let (block, _, bits) = free.last_mut().expect("just pushed");
            let this = &block.tasks[id as usize % BITS];
            // SAFETY: nobody else touches the cell before the task is offered, below.
            unsafe { (*this.stored.get()).write(task) };
            let hold = u64::from(count == 0 && holds);
            this.state.store(ADDED | ((count as u64 + hold) * WAIT), Ordering::Release);
            *bits |= u64::from(count == 0) << (id as usize % BITS);
        }
        let mut last = None;
        for &(who, on) in waits {
            // None of the batch runs yet. The first link of each is its own.
            let at = if last.replace(who) == Some(who) { self.more_links() } else { first + who };
            self.link(at, first + who, self.task(first + on));
        }
        for &(who, on) in outside {
            self.wait(first + who, on, &mut false);
        }
        if holds {
            for (_, first, bits) in &mut free {
                for bit in 0..64 {
                    if *bits >> bit & 1 != 0 {
                        let id = *first + bit;
                        for &on in depend {
                            self.wait(id, on, &mut false);
                        }
                        if self.task(id).state.fetch_sub(WAIT, Ordering::AcqRel) & WAITS != WAIT {
                            *bits &= !(1 << bit);
                        }
                    }
                }
            }
        }
        free.into_iter().filter(|f| f.2 != 0).for_each(|(block, _, bits)| block.offer(bits));
        self.offered();
        first
    }

    pub(crate) fn run<'t, R>(board: &Board, f: impl for<'a> FnOnce(&'a Scope<'a, 't>) -> R) -> R {
        let scope = Scope {
            board,
            // SAFETY: zeros are null pointers.
            blocks: unsafe { Blocks::new() },
            // SAFETY: atomics.
            links: unsafe { Blocks::new() },
            linked: AtomicUsize::new(0),
            caller: UnsafeCell::new(None),
            asleep: AtomicBool::new(false),
            panic: AtomicPtr::new(ptr::null_mut()),
            added: Apart(AtomicUsize::new(0)),
            done: Apart(AtomicUsize::new(0)),
            _exact: PhantomData,
        };
        let result = catch_unwind(AssertUnwindSafe(|| f(&scope)));
        // Nothing here unwinds: tasks may still borrow what the caller owns.
        scope.wait_for_all();
        let panic = scope.panic.swap(ptr::null_mut(), Ordering::Acquire);
        match result {
            Err(p) => {
                if !panic.is_null() {
                    // SAFETY: from `Box::into_raw` in `keep`; the swap took it.
                    drop(unsafe { Box::from_raw(panic) });
                }
                resume_unwind(p)
            }
            // SAFETY: as above.
            Ok(_) if !panic.is_null() => resume_unwind(*unsafe { Box::from_raw(panic) }),
            Ok(result) => result,
        }
    }
}

impl Scope<'_, '_> {
    /// The block of a task that is there.
    fn block(&self, id: u32) -> &Block {
        self.block_or_none(id).expect("the task was added")
    }

    fn block_or_none(&self, id: u32) -> Option<&Block> {
        // SAFETY: null, or a block of the board, set in `block_or_new`.
        unsafe { self.blocks.get(id as usize / BITS).load(Ordering::Acquire).as_ref() }
    }

    fn block_or_new(&self, id: u32) -> &Block {
        self.block_or_none(id).unwrap_or_else(|| {
            let new = self.board.claim(self.address());
            let at = self.blocks.get(id as usize / BITS);
            match at.compare_exchange(ptr::null_mut(), ptr::from_ref(new).cast_mut(), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => new,
                Err(first) => {
                    new.free(0);
                    // SAFETY: a block of the board.
                    unsafe { &*first }
                }
            }
        })
    }

    fn task(&self, id: u32) -> &Task {
        &self.block(id).tasks[id as usize % BITS]
    }

    /// Numbers for `n` tasks, one after the other. Gives the first.
    fn number(&self, n: usize) -> u32 {
        let first = self.added.0.fetch_add(n, Ordering::Relaxed);
        // Too late to undo, and too many to ever get here by adding one at a time.
        if first.checked_add(n).is_none_or(|end| end > IN_BATCH as usize) {
            std::process::abort();
        }
        low(first as u64)
    }

    /// A link for a task whose own is taken.
    fn more_links(&self) -> u32 {
        let at = self.linked.fetch_add(1, Ordering::Relaxed);
        if at >= OWN as usize - 1 {
            std::process::abort();
        }
        low(at as u64) + OWN
    }

    /// Link `at`: below [`OWN`], that of the task with this number.
    fn link_at(&self, at: u32) -> &AtomicU64 {
        if at < OWN { &self.block(at).links[at as usize % BITS] } else { self.links.get((at - OWN) as usize) }
    }

    /// Panics unless the task is there.
    pub(crate) fn check(&self, id: u32) {
        let there = (id as usize) < self.added.0.load(Ordering::Relaxed)
            && self.block_or_none(id).is_some_and(|b| b.tasks[id as usize % BITS].state.load(Ordering::Relaxed) & ADDED != 0);
        assert!(there, "a task depends on task {id}, which is not there yet");
    }

    /// `id` waits for `on`, unless that is done. `id` holds until this returns. `own`: its own link is
    /// not taken.
    fn wait(&self, id: u32, on: u32, own: &mut bool) {
        let (this, on) = (self.task(id), self.task(on));
        let mut state = on.state.load(Ordering::Acquire);
        if state & DONE == 0 {
            this.state.fetch_add(WAIT, Ordering::Relaxed);
            state = self.link(if *own { id } else { self.more_links() }, id, on);
            if state & DONE == 0 {
                *own = false;
                return;
            }
            this.state.fetch_sub(WAIT, Ordering::Relaxed);
        }
        if state & FAILED != 0 {
            this.state.fetch_or(FAILED, Ordering::Relaxed);
        }
    }

    /// Puts `id` on the list of `on`, by link `at`, unless `on` is done. Gives the state of `on`.
    ///
    /// A link is the number of who waits, and in the upper half that of the next link, plus 1.
    fn link(&self, at: u32, id: u32, on: &Task) -> u64 {
        let link = self.link_at(at);
        let mut state = on.state.load(Ordering::Acquire);
        while state & DONE == 0 {
            link.store(u64::from(low(state)) << 32 | u64::from(id), Ordering::Relaxed);
            match on.state.compare_exchange_weak(state, state & !u64::from(u32::MAX) | u64::from(at + 1), Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => state = now,
            }
        }
        state
    }

    /// Puts a task on the board: it waits for nothing. Then [`offered`](Self::offered) is to be
    /// called.
    fn offer(&self, id: u32) {
        self.block(id).offer(1 << (id as usize % BITS));
    }

    /// Sees to it that somebody runs what was just offered: either whoever goes to sleep sees the
    /// task, or it is seen here that it sleeps. For that, all these accesses are `SeqCst`.
    #[inline]
    fn offered(&self) {
        if !self.board.wake() && !self.wake_caller() {
            self.board.grow();
        }
    }

    /// The caller is one more thread that may help, if no other can. Woken once each time it sleeps;
    /// `false` if it does not.
    #[inline]
    pub(crate) fn wake_caller(&self) -> bool {
        let asleep = self.asleep.load(Ordering::SeqCst) && self.asleep.swap(false, Ordering::SeqCst);
        if asleep {
            // SAFETY: written before `asleep` was first set, and never again.
            if let Some(caller) = unsafe { &*self.caller.get() } {
                caller.unpark();
            }
        }
        asleep
    }

    pub(crate) fn address(&self) -> *mut () {
        ptr::from_ref(self).cast_mut().cast()
    }

    /// Runs a task just taken from the board, and then what waited only for it, one after the
    /// other: a chain stays on one thread. The others are offered. Gives how many it ran, to be
    /// counted by [`finish`](Self::finish).
    ///
    /// # Safety
    /// The task was offered, and taken by this call alone.
    pub(crate) unsafe fn run_task<'a>(&'a self, mut task: &'a Task) -> usize {
        let mut ran = 1;
        loop {
            let failed = task.state.load(Ordering::Relaxed) & FAILED != 0;
            // SAFETY: stored before it was offered, and taken once.
            let result = catch_unwind(AssertUnwindSafe(|| unsafe { Stored::call((*task.stored.get()).as_mut_ptr(), !failed) }));
            let Some(next) = self.end(task, result.map_or_else(|p| self.keep(p), |()| 0)) else { return ran };
            task = self.task(next);
            ran += 1;
        }
    }

    /// The task is done, and `failed` is [`FAILED`] or 0: counts down those that wait for it. Gives
    /// one that waits for nothing more, and offers the others.
    fn end(&self, task: &Task, failed: u64) -> Option<u32> {
        // From here on nobody is added to its list.
        let state = task.state.fetch_or(DONE | failed, Ordering::AcqRel);
        let (mut at, failed) = (low(state), (state | failed) & FAILED);
        let (mut next, mut offered) = (None, false);
        while at != 0 {
            let wait = self.link_at(at - 1).load(Ordering::Relaxed);
            let (id, state) = (low(wait), &self.task(low(wait)).state);
            if failed != 0 {
                state.fetch_or(FAILED, Ordering::Relaxed);
            }
            if state.fetch_sub(WAIT, Ordering::AcqRel) & WAITS == WAIT {
                if next.is_none() {
                    next = Some(id);
                } else {
                    self.offer(id);
                    offered = true;
                }
            }
            at = low(wait >> 32);
        }
        if offered {
            self.offered();
        }
        next
    }

    /// Keeps `p` unless a panic is kept already. Gives [`FAILED`].
    fn keep(&self, p: Panic) -> u64 {
        let p = Box::into_raw(Box::new(p));
        if self.panic.compare_exchange(ptr::null_mut(), p, Ordering::AcqRel, Ordering::Acquire).is_err() {
            // SAFETY: just made, never shared.
            drop(unsafe { Box::from_raw(p) });
        }
        FAILED
    }

    /// Counts tasks as done. The last ones wake the caller, unless `here`: this is its thread.
    ///
    /// # Safety
    /// `this` is alive, and so many are done and not counted. It may be gone after.
    pub(crate) unsafe fn finish(this: *const Self, tasks: usize, here: bool) {
        // SAFETY: alive until all are counted. Then it may be gone, so no reference to the whole of
        // it is held, and the caller's handle is taken out before.
        unsafe {
            let done = &(*this).done.0;
            if here {
                done.fetch_add(tasks, Ordering::AcqRel);
                return;
            }
            let mut n = done.load(Ordering::Acquire);
            loop {
                // Those counted in `n` are seen with all they added, so this is never too few when
                // these are the last.
                let last = n & CALLER != 0 && (n & !CALLER) + tasks == (*this).added.0.load(Ordering::Relaxed);
                let caller = if last { (*(*this).caller.get()).clone() } else { None };
                match done.compare_exchange_weak(n, n + tasks, Ordering::AcqRel, Ordering::Acquire) {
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

    /// The closure has added its tasks: helps until all are done, sleeps while the last of them run
    /// elsewhere, and gives the blocks back.
    fn wait_for_all(&self) {
        let all_done = || self.done.0.load(Ordering::Acquire) & !CALLER == self.added.0.load(Ordering::Relaxed);
        let mut known = false;
        while !all_done() {
            if self.board.help(self.address()) {
                continue;
            }
            if !known {
                known = true;
                // SAFETY: nobody reads it before one of the two below says that it is there.
                unsafe { *self.caller.get() = Some(std::thread::current()) };
                self.done.0.fetch_or(CALLER, Ordering::AcqRel);
            }
            // Either whoever offers a task sees `asleep`, or the task is seen here.
            self.asleep.store(true, Ordering::SeqCst);
            if !self.board.any_ready_of(self.address()) && !all_done() {
                std::thread::park();
            }
            self.asleep.store(false, Ordering::Relaxed);
        }
        let added = self.added.0.load(Ordering::Relaxed);
        for first in (0..added).step_by(BITS) {
            self.block(low(first as u64)).free((added - first).min(BITS));
        }
    }
}
