//! [`ExecBatch`]: tasks gathered on one thread, to enter an executor at once.

use alloc::vec::Vec;
use core::marker::PhantomData;
use core::mem;

use crate::scope::{Scope, Stored};
use crate::Executable;

/// Set in the numbers that [`ExecBatch::add`] gives. A scope has no such numbers.
pub(crate) const IN_BATCH: u32 = 1 << 31;

/// Tasks that enter a scope together: `e.execute(batch)` costs the threads that share the scope as
/// much as one task does. Nothing runs before.
///
/// Each task may depend on others of the batch, by what [`add`](Self::add) gave, and on tasks that
/// are in the scope already, by their number; both kinds fit in one list. When the batch enters,
/// `e.execute(batch, Some(vec![id]))` makes all of it depend on more.
///
/// The tasks get their numbers when they enter, one after the other: `execute` gives that of the
/// task added first.
///
/// Elsewhere it is a task like any other, that runs its tasks in order.
#[derive(Default)]
pub struct ExecBatch<'t> {
    tasks: Vec<Stored>,
    /// Who waits, and for whom of the batch, by place. In the order of the first.
    waits: Vec<(u32, u32)>,
    /// Who waits, by place, and for which task of the scope.
    outside: Vec<(u32, u32)>,
    _tasks: PhantomData<&'t mut &'t ()>,
}

// SAFETY: the tasks are `Send`, see `add`.
unsafe impl Send for ExecBatch<'_> {}

impl<'t> ExecBatch<'t> {
    pub const fn new() -> Self {
        Self { tasks: Vec::new(), waits: Vec::new(), outside: Vec::new(), _tasks: PhantomData }
    }

    /// Adds a task, to run after those in `depend`. Gives a number for later tasks of this batch to
    /// depend on; it means nothing elsewhere.
    ///
    /// # Panics
    /// If it depends on a task of the batch that is not there yet. A task that is not in the scope
    /// is only found out when the batch enters: [`Scope::execute`] panics.
    pub fn add(&mut self, task: impl Executable + 't, depend: Option<Vec<u32>>) -> u32 {
        let at = u32::try_from(self.tasks.len()).ok().filter(|at| at & IN_BATCH == 0).expect("a batch has fewer than 2^31 tasks");
        let depend = depend.unwrap_or_default();
        if let Some(on) = depend.iter().map(|on| on ^ IN_BATCH).find(|on| (at..IN_BATCH).contains(on)) {
            panic!("task {at} of the batch depends on its task {on}, which is not there yet");
        }
        for on in depend {
            if on & IN_BATCH == 0 {
                self.outside.push((at, on));
            } else {
                self.waits.push((at, on ^ IN_BATCH));
            }
        }
        self.tasks.push(Stored::new(task));
        at | IN_BATCH
    }
}

impl Executable for ExecBatch<'_> {
    fn execute(mut self) {
        for mut task in mem::take(&mut self.tasks) {
            // If one panics, the others are leaked.
            // SAFETY: each is run once.
            unsafe { Stored::call(&raw mut task, true) };
        }
    }

    fn enter<'s>(mut self, scope: &'s Scope<'s, '_>, depend: &[u32]) -> u32
    where
        Self: Sized + 's,
    {
        self.outside.iter().for_each(|&(_, on)| scope.check(on));
        // SAFETY: the tasks live for `'s`, and are the scope's from here on.
        unsafe { scope.add_all(mem::take(&mut self.tasks), &self.waits, &self.outside, depend) }
    }
}

impl Drop for ExecBatch<'_> {
    fn drop(&mut self) {
        for mut task in self.tasks.drain(..) {
            // SAFETY: never run, and dropped once.
            unsafe { Stored::call(&raw mut task, false) };
        }
    }
}
