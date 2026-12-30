//! [`Executor`], the interface, and the executors.

extern crate std;

use alloc::sync::Arc;
use core::num::NonZeroUsize;
use core::ops::RangeInclusive;

use crate::board::Board;
use crate::{Executable, Scope};

/// Runs tasks.
pub trait Executor {
    /// How many tasks it may run at once.
    fn threads(&self) -> usize;

    /// Calls `f` with a [`Scope`] to add tasks to, by [`Scope::execute`]. They may start at once,
    /// and may borrow anything that outlives this call: it returns once all of them are done, and
    /// those they added.
    ///
    /// A thread that waits here runs tasks of this scope only, so nothing else piles up on its
    /// stack.
    ///
    /// # Panics
    /// With the first panic a task raised, or that of `f`, once all tasks are done. Tasks that
    /// waited for one that panicked are dropped, not run.
    fn scope<'t, R>(&self, f: impl for<'s> FnOnce(&'s Scope<'s, 't>) -> R) -> R;

    /// Runs one task, or one [`ExecBatch`](crate::ExecBatch), and gives its number. Done when it
    /// returns; to go on meanwhile, add the task to a [`scope`](Executor::scope).
    fn execute<'t>(&self, task: impl Executable + 't) -> u32 {
        // Nothing is there yet to depend on.
        self.scope(|s: &Scope<'_, 't>| s.execute(task, None))
    }
}

/// Runs each task on the calling thread, at the end of the scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SingleThreadExecutor;

impl Executor for SingleThreadExecutor {
    #[inline]
    fn threads(&self) -> usize {
        1
    }

    fn scope<'t, R>(&self, f: impl for<'s> FnOnce(&'s Scope<'s, 't>) -> R) -> R {
        Scope::run(&Board::alone(), f)
    }
}

/// A thread pool of fixed size. `n` workers: `n - 1` pool threads, started once, and whichever
/// thread calls. Lock-free: threads find tasks in one table of bitmaps, and sleep while there are
/// none.
pub struct FixedThreadPoolExecutor {
    board: Arc<Board>,
}

impl Default for FixedThreadPoolExecutor {
    /// The configured worker count: `FUNCTABLE_THREADS` at build time, else one per CPU.
    fn default() -> Self {
        match option_env!("FUNCTABLE_THREADS").and_then(|n| n.parse().ok()).and_then(NonZeroUsize::new) {
            Some(n) => Self::from(n),
            None => Self::from(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)),
        }
    }
}

impl From<NonZeroUsize> for FixedThreadPoolExecutor {
    /// Starts `n - 1` pool threads, or as many as the system allows: with none, the caller runs
    /// everything alone.
    fn from(n: NonZeroUsize) -> Self {
        let pool = n.get() - 1;
        Self { board: Board::start_pool(pool, pool, None) }
    }
}

impl Executor for FixedThreadPoolExecutor {
    /// The pool and the calling thread.
    #[inline]
    fn threads(&self) -> usize {
        self.board.alive() + 1
    }

    fn scope<'t, R>(&self, f: impl for<'s> FnOnce(&'s Scope<'s, 't>) -> R) -> R {
        Scope::run(&self.board, f)
    }
}

impl Drop for FixedThreadPoolExecutor {
    fn drop(&mut self) {
        self.board.quit();
    }
}

/// The former name of [`FixedThreadPoolExecutor`].
pub type MultiThreadExecutor = FixedThreadPoolExecutor;

/// A thread pool that grows while it is busy, and shrinks when it is not. Otherwise like
/// [`FixedThreadPoolExecutor`], lock-free too.
///
/// ```
/// use functable::{Executor, FlexibleThreadPoolExecutor};
///
/// // 2 workers at first, up to 16: one more whenever over 8 tasks wait and no worker is free.
/// let exec = FlexibleThreadPoolExecutor::new(2..=16, 8);
/// let mut squares = [0; 100];
/// exec.scope(|e| {
///     for (i, out) in squares.iter_mut().enumerate() {
///         e.execute(move || *out = i * i, None);
///     }
/// });
/// assert_eq!(squares[99], 9801);
/// ```
pub struct FlexibleThreadPoolExecutor {
    board: Arc<Board>,
}

impl FlexibleThreadPoolExecutor {
    /// `workers`: the lower and the upper limit, both counting the calling thread, as in
    /// [`FixedThreadPoolExecutor`]. The lower number is started here and stays.
    ///
    /// `busy`: when more tasks than this are ready to run, and no worker is free to take them, one
    /// more thread is started; and so on, one at a time, up to the upper limit. With 0, any task
    /// that has to wait for a worker is enough. Tasks that wait for other tasks do not count.
    ///
    /// Threads above the lower limit end after a second without work. If the system gives no more
    /// threads, the pool does with those it has.
    ///
    /// # Panics
    /// If the lower limit is 0, or above the upper one.
    pub fn new(workers: RangeInclusive<usize>, busy: usize) -> Self {
        let (low, high) = workers.into_inner();
        assert!(0 < low && low <= high, "a pool of {low} to {high} workers");
        Self { board: Board::start_pool(low - 1, high - 1, Some(busy)) }
    }

    /// How many workers there are now, the calling thread included.
    pub fn current_threads(&self) -> usize {
        self.board.alive() + 1
    }
}

impl Executor for FlexibleThreadPoolExecutor {
    /// The upper limit. See [`current_threads`](Self::current_threads) for how many there are.
    #[inline]
    fn threads(&self) -> usize {
        self.board.seats() + 1
    }

    fn scope<'t, R>(&self, f: impl for<'s> FnOnce(&'s Scope<'s, 't>) -> R) -> R {
        Scope::run(&self.board, f)
    }
}

impl Drop for FlexibleThreadPoolExecutor {
    fn drop(&mut self) {
        self.board.quit();
    }
}
