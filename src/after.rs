//! [`After`]: a task with dependencies, so a plain function or closure can have them.

use alloc::collections::VecDeque;

use crate::{BoxExecute, Dependency, Execute};

/// `task`, to run after the dependencies added with [`depend_on`](Self::depend_on) and
/// [`wait_for`](Self::wait_for), which are handed out in the order they were added, before any
/// `task` has itself.
pub struct After<'t, E> {
    /// The next one to hand out, here so that a single dependency allocates nothing.
    first: Option<Dependency<'t>>,
    more: VecDeque<Dependency<'t>>,
    task: E,
}

impl<'t, E: Execute<'t>> After<'t, E> {
    /// `task` with no added dependency yet.
    pub fn new(task: E) -> Self {
        Self { first: None, more: VecDeque::new(), task }
    }

    /// Waits for the task at place `at` of the same batch, see [`Dependency::Task`].
    pub fn wait_for(&mut self, at: usize) {
        self.add(Dependency::Task(at));
    }

    /// Adds some work to be done first, and the task that does it, see [`Dependency::Work`].
    pub fn depend_on(&mut self, key: u64, work: impl Execute<'t, Output = ()>) {
        self.add(Dependency::Work(key, BoxExecute::new(work)));
    }

    #[inline]
    fn add(&mut self, dep: Dependency<'t>) {
        if self.first.is_none() && self.more.is_empty() {
            self.first = Some(dep);
        } else {
            self.more.push_back(dep);
        }
    }
}

impl<'t, E: Execute<'t>> Execute<'t> for After<'t, E> {
    type Output = E::Output;

    fn execute(self) -> E::Output {
        self.task.execute()
    }

    fn depend(&mut self) -> Option<Dependency<'t>> {
        self.first.take().or_else(|| self.more.pop_front()).or_else(|| self.task.depend())
    }

    fn finished(&self) -> bool {
        self.task.finished()
    }
}
