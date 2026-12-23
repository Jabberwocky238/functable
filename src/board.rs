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

extern crate std;

use alloc::boxed::Box;
use core::array;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, Ordering};
use std::thread::Thread;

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

pub(crate) struct Board {
    first: Page,
    /// The pool threads that found nothing to do, each a bit.
    idle: Box<[AtomicU64]>,
    /// A thread was woken and has not looked for work yet.
    waking: AtomicBool,
    /// Handles of the pool threads, to wake them. Each is set by the thread itself before it is
    /// ever idle.
    threads: Box<[AtomicPtr<Thread>]>,
    quit: AtomicBool,
}

impl Board {
    /// For at most `threads` pool threads.
    pub(crate) fn new(threads: usize) -> Self {
        Self {
            first: Page::default(),
            idle: (0..threads.div_ceil(BITS)).map(|_| AtomicU64::new(0)).collect(),
            waking: AtomicBool::new(false),
            threads: (0..threads).map(|_| AtomicPtr::new(ptr::null_mut())).collect(),
            quit: AtomicBool::new(false),
        }
    }

    /// Pool thread `me`: runs tasks of any scope, parks when there are none, until told to quit.
    pub(crate) fn serve(&self, me: usize) {
        self.threads[me].store(Box::into_raw(Box::new(std::thread::current())), Ordering::Release);
        let (idle, bit) = (&self.idle[me / BITS], 1 << (me % BITS));
        let mut page = &self.first;
        while !self.quit.load(Ordering::Acquire) {
            if self.help_any(&mut page, me) {
                continue;
            }
            // Either whoever offers a task sees the bit, or the task is seen here.
            idle.fetch_or(bit, Ordering::SeqCst);
            if !self.any_ready(|_| true) && !self.quit.load(Ordering::Acquire) {
                std::thread::park();
            }
            if idle.fetch_and(!bit, Ordering::AcqRel) & bit == 0 {
                // Woken by `wake`: whoever offers a task from here on wakes another. A task offered
                // before is seen when looking for work.
                self.waking.store(false, Ordering::SeqCst);
            }
        }
    }

    /// Tells the pool threads to quit. They are still to be unparked.
    pub(crate) fn quit(&self) {
        self.quit.store(true, Ordering::Release);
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
            let Some((tasks, more)) = block.take(self.threads.is_empty()) else {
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
    /// (`more`: in the same block). If only the caller of the scope is, it wakes for its own.
    #[inline]
    fn share(&self, more: bool, scope: &Scope<'_, '_>) {
        if self.any_idle() {
            if more || self.any_ready(|_| true) {
                self.wake();
            }
        } else if more {
            scope.wake_caller();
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
                        let thread = self.threads[w * BITS + bit.trailing_zeros() as usize].load(Ordering::Acquire);
                        // SAFETY: set before the bit ever was; freed only when the board is dropped.
                        unsafe { &*thread }.unpark();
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
        for thread in &mut self.threads {
            let thread = *thread.get_mut();
            if !thread.is_null() {
                // SAFETY: from `Box::into_raw` in `serve`, whose thread has ended.
                drop(unsafe { Box::from_raw(thread) });
            }
        }
    }
}
