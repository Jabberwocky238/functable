//! [`Executor`], the interface, and the two executors.

extern crate std;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::num::NonZeroUsize;
use std::thread::JoinHandle;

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
        Scope::run(&Board::new(0), f)
    }
}

/// A thread pool. `n` workers: `n - 1` pool threads, started once, and whichever thread calls.
/// Lock-free: threads find tasks in one table of bitmaps, and sleep while there are none.
pub struct MultiThreadExecutor {
    board: Arc<Board>,
    pool: Vec<JoinHandle<()>>,
}

/// Stack of a pool thread: 4 MiB, and no more. A task that recurses deeply keeps its own work
/// stack on the heap, or adds tasks instead.
const POOL_STACK: usize = 4 << 20;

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
    /// Starts `n - 1` pool threads, or as many as the system allows: with none, the caller runs
    /// everything alone.
    fn from(n: NonZeroUsize) -> Self {
        let board = Arc::new(Board::new(n.get() - 1));
        let pool = (0..n.get() - 1)
            .map_while(|me| {
                let board = Arc::clone(&board);
                std::thread::Builder::new().stack_size(POOL_STACK).spawn(move || board.serve(me)).ok()
            })
            .collect();
        Self { board, pool }
    }
}

impl Executor for MultiThreadExecutor {
    /// The pool and the calling thread.
    #[inline]
    fn threads(&self) -> usize {
        self.pool.len() + 1
    }

    fn scope<'t, R>(&self, f: impl for<'s> FnOnce(&'s Scope<'s, 't>) -> R) -> R {
        Scope::run(&self.board, f)
    }
}

impl Drop for MultiThreadExecutor {
    fn drop(&mut self) {
        self.board.quit();
        for t in self.pool.drain(..) {
            t.thread().unpark();
            // A pool thread never panics: a task's panic is caught and resumed in its caller.
            let _ = t.join();
        }
    }
}
