//! [`Board`]: the table of all tasks of an executor. Lock-free.
//!
//! A [`Block`] is 64 tasks of one scope, with a bitmap of those that may be taken. Offering a task
//! sets its bit, taking it clears the bit: whoever cleared it has it. Blocks are made as needed and
//! stay, for one scope after the other, so one may be looked at at any time.
//!
//! A bit that is set names a task that waits to be run, so its scope is alive, and whoever takes
//! it may follow the block to the scope, even if the block had another one when it was looked at
//! first.
//!
//! Nobody spins. A thread without work says so in a bitmap, looks once more, and parks. There is
//! one signal, [`Board::wake`], and one of it at a time: whoever offers a task wakes a thread
//! unless one is on its way already, and whoever takes a task while there are more wakes the next.
//!
//! A board made with a `busy` limit has more seats than threads at first. Whoever offers or takes a
//! task when nobody is left to wake, and more tasks than that wait, starts one more thread, one at a
//! time ([`Board::grow`]). A thread too many leaves after [`KEEP`] without work. Nothing relies on
//! either: the caller of a scope can always run its tasks alone.

extern crate std;

use alloc::boxed::Box;
use alloc::sync::{Arc, Weak};
use core::array;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};
use core::time::Duration;
use std::thread::{JoinHandle, Thread};
use std::time::Instant;

use crate::Scope;
use crate::scope::Task;

/// Tasks per block, and blocks per page: the bits of a word.
pub(crate) const BITS: usize = 64;

/// 64 tasks of a scope. What is looked at to find work comes first.
#[repr(C)]
pub(crate) struct Block {
    /// The tasks offered and not taken.
    ready: AtomicU64,
    /// The [`Scope`]. Set before the first bit is.
    scope: AtomicPtr<()>,
    /// Its place in the page.
    at: usize,
    page: *const Page,
    pub(crate) tasks: [Task; BITS],
    /// One for each task: see [`Scope`].
    pub(crate) links: [AtomicU64; BITS],
}

// SAFETY: the page is `Sync`, and has the block, not the other way round. Tasks see to themselves.
unsafe impl Sync for Block {}

impl Block {
    /// Takes the first task offered, or `all`. Gives the bits, and whether there are more.
    #[inline]
    fn take(&self, all: bool) -> Option<(u64, bool)> {
        if all {
            return Some((self.ready.swap(0, Ordering::SeqCst), false)).filter(|t| t.0 != 0);
        }
        let mut ready = self.ready.load(Ordering::Relaxed);
        while ready != 0 {
            let bit = ready.isolate_lowest_one();
            ready = self.ready.fetch_and(!bit, Ordering::SeqCst);
            if ready & bit != 0 {
                return Some((bit, ready != bit));
            }
        }
        None
    }

    fn any_ready(&self) -> bool {
        self.ready.load(Ordering::SeqCst) != 0
    }

    fn is_of(&self, scope: *mut ()) -> bool {
        self.scope.load(Ordering::Relaxed) == scope
    }

    fn page(&self) -> &Page {
        // SAFETY: the page has the block.
        unsafe { &*self.page }
    }

    /// Offers tasks, as bits. Then [`Board::wake`] is to be called.
    #[inline]
    pub(crate) fn offer(&self, tasks: u64) {
        // If others are offered here, whoever offered the first of them makes it hot.
        if self.ready.fetch_or(tasks, Ordering::SeqCst) == 0 {
            self.page().hot.fetch_or(1 << self.at, Ordering::SeqCst);
        }
    }

    /// Gives the block back, of which the first `tasks` were used. They are all done, and nobody
    /// adds any more.
    pub(crate) fn free(&self, tasks: usize) {
        self.tasks[..tasks].iter().for_each(Task::clear);
        self.page().used.fetch_and(!(1 << self.at), Ordering::Release);
    }

    /// Clears the hot bit of a block found empty; `true` if it is not empty after all, and hot.
    ///
    /// A task may be offered in between: if its hot bit was set before the one here is cleared,
    /// the load after sees the task.
    fn cool(&self) -> bool {
        let hot = &self.page().hot;
        hot.fetch_and(!(1 << self.at), Ordering::AcqRel);
        let ready = self.any_ready();
        if ready {
            hot.fetch_or(1 << self.at, Ordering::AcqRel);
        }
        ready
    }
}

struct Page {
    /// The blocks that belong to a scope.
    used: AtomicU64,
    /// The blocks to look at: set after a bit is set in a block, cleared by who finds it empty.
    hot: AtomicU64,
    /// Null until first used.
    blocks: [AtomicPtr<Block>; BITS],
    /// The page after this one, or null.
    next: AtomicPtr<Page>,
}

impl Default for Page {
    fn default() -> Self {
        Self { used: AtomicU64::new(0), hot: AtomicU64::new(0), blocks: array::from_fn(|_| AtomicPtr::new(ptr::null_mut())), next: AtomicPtr::new(ptr::null_mut()) }
    }
}

impl Page {
    fn next(&self) -> Option<&Self> {
        // SAFETY: null, or from `Box::into_raw` in `next_or_new`; freed only when the board is dropped.
        unsafe { self.next.load(Ordering::Acquire).as_ref() }
    }

    fn next_or_new(&self) -> &Self {
        if let Some(next) = self.next() {
            return next;
        }
        let new = Box::into_raw(Box::<Self>::default());
        match self.next.compare_exchange(ptr::null_mut(), new, Ordering::AcqRel, Ordering::Acquire) {
            // SAFETY: just made; freed only when the board is dropped.
            Ok(_) => unsafe { &*new },
            Err(first) => {
                // SAFETY: `new` was never shared; `first` as in `next`.
                unsafe {
                    drop(Box::from_raw(new));
                    &*first
                }
            }
        }
    }

    /// Takes a free block for a scope.
    fn claim(&self, scope: *mut ()) -> Option<&Block> {
        let mut used = self.used.load(Ordering::Relaxed);
        while used != u64::MAX {
            let free = (!used).isolate_lowest_one();
            // Acquire: what the scope before did with the block is over.
            used = self.used.fetch_or(free, Ordering::Acquire);
            if used & free == 0 {
                let at = free.trailing_zeros() as usize;
                let block = self.block(at).unwrap_or_else(|| self.make(at));
                block.scope.store(scope, Ordering::Relaxed);
                return Some(block);
            }
        }
        None
    }

    fn block(&self, at: usize) -> Option<&Block> {
        // SAFETY: null, or from `Box::into_raw` in `make`; freed only with the page.
        unsafe { self.blocks[at].load(Ordering::Acquire).as_ref() }
    }

    /// Makes block `at`, which only the thread that claimed it does.
    #[cold]
    fn make(&self, at: usize) -> &Block {
        let new = Box::into_raw(Box::new(Block {
            ready: AtomicU64::new(0),
            scope: AtomicPtr::new(ptr::null_mut()),
            at,
            page: self,
            tasks: array::from_fn(|_| Task::default()),
            links: array::from_fn(|_| AtomicU64::new(0)),
        }));
        self.blocks[at].store(new, Ordering::Release);
        // SAFETY: just made; freed only with the page.
        unsafe { &*new }
    }

    /// The hot blocks.
    fn hot(&self) -> impl Iterator<Item = &Block> {
        bits(self.hot.load(Ordering::SeqCst)).filter_map(|at| self.block(at))
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        for block in &mut self.blocks {
            let block = *block.get_mut();
            if !block.is_null() {
                // SAFETY: from `Box::into_raw` in `make`; nobody else has the board any more.
                drop(unsafe { Box::from_raw(block) });
            }
        }
    }
}

/// The places of the bits set, lowest first.
fn bits(word: u64) -> impl Iterator<Item = usize> {
    let rest = |w: &u64| Some(w & (w - 1)).filter(|&w| w != 0);
    core::iter::successors(Some(word).filter(|&w| w != 0), rest).map(|w| w.trailing_zeros() as usize)
}

/// Stack of a pool thread: 4 MiB, and no more. A task that recurses deeply keeps its own work
/// stack on the heap, or adds tasks instead.
const POOL_STACK: usize = 4 << 20;

/// How long a thread above the lower limit stays without work.
const KEEP: Duration = Duration::from_secs(1);

/// A place for a pool thread. Threads may come and go; the seat stays.
#[derive(Default)]
struct Seat {
    taken: AtomicBool,
    /// Its handle, to wake it. Set by the thread itself before it is ever idle.
    thread: AtomicPtr<Thread>,
    /// To join it. Set by who started it; whoever swaps it out has it.
    join: AtomicPtr<JoinHandle<()>>,
    /// How many calls of [`Board::wake`] are through with `thread`.
    woken: AtomicUsize,
}

impl Seat {
    /// Takes the handle to join the thread with, if it is there.
    fn take_join(&self) -> Option<Box<JoinHandle<()>>> {
        let join = self.join.swap(ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: from `Box::into_raw` in `start`; the swap took it.
        (!join.is_null()).then(|| unsafe { Box::from_raw(join) })
    }

    /// Frees the handle of a thread that nobody wakes any more.
    fn clear(&self) {
        let thread = self.thread.swap(ptr::null_mut(), Ordering::AcqRel);
        if !thread.is_null() {
            // SAFETY: from `Box::into_raw` in `serve`; the swap took it.
            drop(unsafe { Box::from_raw(thread) });
        }
    }
}

pub(crate) struct Board {
    first: Page,
    /// The pool threads that found nothing to do, each a bit.
    idle: Box<[AtomicU64]>,
    /// A thread was woken and has not looked for work yet.
    waking: AtomicBool,
    /// One for each pool thread there may be.
    seats: Box<[Seat]>,
    /// How many are taken.
    alive: AtomicUsize,
    /// How many threads stay, work or not.
    low: usize,
    /// With more tasks than this waiting, another thread is started. `None`: never.
    busy: Option<usize>,
    /// A thread was started by [`grow`](Self::grow) and does not run yet.
    starting: AtomicBool,
    /// The system gave no thread when last asked, and none has left since.
    refused: AtomicBool,
    /// Itself, for the threads it starts.
    this: Weak<Self>,
    quit: AtomicBool,
}

impl Board {
    /// Without pool threads.
    pub(crate) fn alone() -> Self {
        Self::new(0, 0, None, Weak::new())
    }

    /// Starts `low` pool threads, or as many as the system allows. See [`Board`] for the others.
    pub(crate) fn start_pool(low: usize, high: usize, busy: Option<usize>) -> Arc<Self> {
        let board = Arc::new_cyclic(|this| Self::new(low, high, busy, Weak::clone(this)));
        let _ = (0..low).all(|_| board.start());
        board
    }

    fn new(low: usize, high: usize, busy: Option<usize>, this: Weak<Self>) -> Self {
        Self {
            first: Page::default(),
            idle: (0..high.div_ceil(BITS)).map(|_| AtomicU64::new(0)).collect(),
            waking: AtomicBool::new(false),
            seats: (0..high).map(|_| Seat::default()).collect(),
            alive: AtomicUsize::new(0),
            low,
            busy,
            starting: AtomicBool::new(false),
            refused: AtomicBool::new(false),
            this,
            quit: AtomicBool::new(false),
        }
    }

    /// How many pool threads there are now.
    pub(crate) fn alive(&self) -> usize {
        self.alive.load(Ordering::Relaxed)
    }

    /// How many pool threads there may be.
    pub(crate) fn seats(&self) -> usize {
        self.seats.len()
    }

    /// Starts a pool thread; `false` if there is no seat, or the system gives none.
    fn start(&self) -> bool {
        let free = |s: &Seat| !s.taken.load(Ordering::Relaxed) && !s.taken.swap(true, Ordering::Acquire);
        let Some(board) = self.this.upgrade() else { return false };
        let Some(me) = self.seats.iter().position(free) else { return false };
        self.alive.fetch_add(1, Ordering::Relaxed);
        let started = std::thread::Builder::new().stack_size(POOL_STACK).spawn(move || board.serve(me));
        if let Ok(join) = started {
            self.seats[me].join.store(Box::into_raw(Box::new(join)), Ordering::Release);
            return true;
        }
        self.refused.store(true, Ordering::Relaxed);
        self.alive.fetch_sub(1, Ordering::Relaxed);
        self.seats[me].taken.store(false, Ordering::Release);
        false
    }

    /// Starts one more thread if too many tasks wait, unless one is starting already: that one calls
    /// this again when it takes its first task.
    #[inline]
    pub(crate) fn grow(&self) {
        if let Some(busy) = self.busy
            && self.alive() < self.seats.len()
            && !self.starting.load(Ordering::Relaxed)
            && !self.refused.load(Ordering::Relaxed)
            && self.more_wait_than(busy)
            && !self.starting.swap(true, Ordering::Relaxed)
            && !self.start()
        {
            self.starting.store(false, Ordering::Relaxed);
        }
    }

    fn more_wait_than(&self, limit: usize) -> bool {
        let mut waiting = 0;
        self.pages().flat_map(Page::hot).any(|b| {
            waiting += b.ready.load(Ordering::Relaxed).count_ones() as usize;
            waiting > limit
        })
    }

    /// Pool thread `me`, not marked idle, leaves if there are more than `low`. `called`: how often
    /// its idle bit was cleared for it. `false` if it is to stay.
    fn leave(&self, me: usize, called: usize) -> bool {
        let seat = &self.seats[me];
        // Whoever cleared the bit may still be about to use the handle, which is freed here.
        if seat.woken.load(Ordering::Acquire) != called {
            return false;
        }
        let fewer = |n: usize| (n > self.low).then(|| n - 1);
        if self.alive.try_update(Ordering::Relaxed, Ordering::Relaxed, fewer).is_err() {
            return false;
        }
        // Not there: whoever started this thread is about to set it, or the pool is being dropped.
        if seat.take_join().is_none() {
            self.alive.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        seat.clear();
        self.refused.store(false, Ordering::Relaxed);
        seat.taken.store(false, Ordering::Release);
        true
    }

    /// Pool thread `me`: runs tasks of any scope, parks when there are none, until told to quit or
    /// not needed any more.
    fn serve(&self, me: usize) {
        let seat = &self.seats[me];
        seat.thread.store(Box::into_raw(Box::new(std::thread::current())), Ordering::Release);
        // Whoever sat here before left only once this was up to date.
        let mut called = seat.woken.load(Ordering::Acquire);
        self.starting.store(false, Ordering::Relaxed);
        let (idle, bit) = (&self.idle[me / BITS], 1 << (me % BITS));
        let mut page = &self.first;
        while !self.quit.load(Ordering::Acquire) {
            if self.help_any(&mut page, me) {
                continue;
            }
            // Either whoever offers a task sees the bit, or the task is seen here.
            idle.fetch_or(bit, Ordering::SeqCst);
            let mut unused = false;
            if !self.any_ready(|_| true) && !self.quit.load(Ordering::Acquire) {
                if self.alive() > self.low {
                    let since = Instant::now();
                    std::thread::park_timeout(KEEP);
                    unused = since.elapsed() >= KEEP;
                } else {
                    std::thread::park();
                }
            }
            // `SeqCst`: whoever saw the bit offered its task before, so it is seen before leaving.
            if idle.fetch_and(!bit, Ordering::SeqCst) & bit == 0 {
                called = called.wrapping_add(1);
                // Woken by `wake`: whoever offers a task from here on wakes another. A task offered
                // before is seen when looking for work.
                self.waking.store(false, Ordering::SeqCst);
            } else if unused && !self.any_ready(|_| true) && self.leave(me, called) {
                return;
            }
        }
    }

    /// Ends the pool threads. No scope is left, so none is started any more.
    pub(crate) fn quit(&self) {
        self.quit.store(true, Ordering::Release);
        for join in self.seats.iter().filter_map(Seat::take_join) {
            join.thread().unpark();
            // A pool thread never panics: a task's panic is caught and resumed in its caller.
            let _ = join.join();
        }
    }

    fn pages(&self) -> impl Iterator<Item = &Page> {
        core::iter::successors(Some(&self.first), |p| p.next())
    }

    fn any_ready(&self, which: impl Fn(&Block) -> bool) -> bool {
        self.pages().any(|p| p.hot().any(|b| b.any_ready() && which(b)))
    }

    /// Whether a task of this scope is offered.
    pub(crate) fn any_ready_of(&self, scope: *mut ()) -> bool {
        self.any_ready(|b| b.is_of(scope))
    }

    /// Runs tasks of one block, looked for from `page` on, where the last ones were. `false` if
    /// there are none.
    fn help_any<'s>(&'s self, page: &mut &'s Page, me: usize) -> bool {
        let from = *page;
        loop {
            let hot = page.hot.load(Ordering::SeqCst);
            if hot != 0 {
                // Each thread another block, as far as there are.
                let at = bits(hot).nth(me % hot.count_ones() as usize);
                if at.and_then(|at| page.block(at)).is_some_and(|b| self.work(b, ptr::null_mut())) {
                    return true;
                }
                // It was empty, and is no longer hot.
                continue;
            }
            *page = page.next().unwrap_or(&self.first);
            if ptr::eq(*page, from) {
                return false;
            }
        }
    }

    /// Runs tasks of one block of this scope; `false` if none is offered.
    pub(crate) fn help(&self, scope: *mut ()) -> bool {
        // A block that changes hands in between only means some tasks of another scope.
        self.pages().any(|page| page.hot().any(|b| b.is_of(scope) && self.work(b, scope)))
    }

    /// Takes and runs tasks of a block, one at a time, until it is empty. `false` if it was. `own`:
    /// the scope that this thread waits for, or null.
    fn work(&self, block: &Block, own: *mut ()) -> bool {
        let mut taken: Option<*const Scope<'_, '_>> = None;
        let mut ran = 0;
        loop {
            // Without pool threads nobody else could run them meanwhile.
            let Some((tasks, more)) = block.take(self.seats.is_empty()) else {
                if block.cool() {
                    continue;
                }
                break;
            };
            let scope = *taken.get_or_insert_with(|| block.scope.load(Ordering::Relaxed).cast_const().cast());
            // SAFETY: the task taken is not finished, so its scope is alive, and the block is still
            // that scope's; taking the bit acquired what was set before it.
            unsafe {
                self.share(more, &*scope);
                for at in bits(tasks) {
                    ran += (*scope).run_task(&block.tasks[at]);
                }
            }
        }
        if let Some(scope) = taken {
            // SAFETY: as above: none of the tasks run here is counted as finished yet.
            unsafe { Scope::finish(scope, ran, ptr::eq(scope.cast(), own)) };
        }
        ran > 0
    }

    /// After taking a task of `scope`: wakes a thread if one is idle and there are more tasks
    /// (`more`: in the same block). If only the caller of the scope is, it wakes for its own. If
    /// nobody is, there may be too few threads.
    #[inline]
    fn share(&self, more: bool, scope: &Scope<'_, '_>) {
        if self.any_idle() {
            if more || self.any_ready(|_| true) {
                self.wake();
            }
        } else if !(more && scope.wake_caller()) {
            self.grow();
        }
    }

    fn any_idle(&self) -> bool {
        self.idle.iter().any(|w| w.load(Ordering::SeqCst) != 0)
    }

    /// Wakes one idle thread, unless one is on its way; `false` if there is none.
    pub(crate) fn wake(&self) -> bool {
        while self.any_idle() {
            if self.waking.load(Ordering::SeqCst) || self.waking.swap(true, Ordering::SeqCst) {
                return true;
            }
            for (w, word) in self.idle.iter().enumerate() {
                let mut idle = word.load(Ordering::Relaxed);
                while idle != 0 {
                    let bit = idle.isolate_lowest_one();
                    idle = word.fetch_and(!bit, Ordering::AcqRel);
                    if idle & bit != 0 {
                        let seat = &self.seats[w * BITS + bit.trailing_zeros() as usize];
                        // SAFETY: set before the bit ever was; the thread does not leave, which frees
                        // it, before this is counted in `woken`.
                        unsafe { &*seat.thread.load(Ordering::Acquire) }.unpark();
                        seat.woken.fetch_add(1, Ordering::Release);
                        return true;
                    }
                }
            }
            // Others woke them all. Meanwhile somebody may have relied on this one, so look again.
            self.waking.store(false, Ordering::SeqCst);
        }
        false
    }

    /// A block for 64 tasks of `scope`, until [`Block::free`]. The scope lives
    /// as long as there are tasks offered in it that are not finished.
    pub(crate) fn claim(&self, scope: *mut ()) -> &Block {
        let mut page = &self.first;
        loop {
            if let Some(block) = page.claim(scope) {
                return block;
            }
            page = page.next_or_new();
        }
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        let mut next = *self.first.next.get_mut();
        while !next.is_null() {
            // SAFETY: from `Box::into_raw` in `next_or_new`; nobody else has the board any more.
            next = *unsafe { Box::from_raw(next) }.next.get_mut();
        }
        self.seats.iter().for_each(Seat::clear);
    }
}
