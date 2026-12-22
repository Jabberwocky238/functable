//! [`Dependency`], what [`Execute::depend`] hands out, and [`BoxExecute`], a boxed task of any
//! type.

use alloc::boxed::Box;

use crate::Execute;

/// Something to be done before a task.
pub enum Dependency<'t> {
    /// The task at this place of the same batch; the executor panics if the batch has none.
    Task(usize),
    /// Work outside the batch, named by a key, and the task that does it. Tasks that need the same
    /// work give the same key, each with its own box: the executor runs one and drops the others.
    Work(u64, BoxExecute<'t>),
}

/// A boxed [`Execute`] of any type, itself a task (a `Box<dyn Execute>` could not be run:
/// [`Execute::execute`] takes `self` by value). It has no output: a dependency leaves its result
/// where the task that needs it looks.
pub struct BoxExecute<'t>(Box<dyn RunBoxed<'t>>);

impl<'t> BoxExecute<'t> {
    pub fn new(task: impl Execute<'t, Output = ()>) -> Self {
        Self(Box::new(task))
    }
}

impl<'t> Execute<'t> for BoxExecute<'t> {
    type Output = ();

    fn execute(self) {
        self.0.run_boxed();
    }

    fn depend(&mut self) -> Option<Dependency<'t>> {
        self.0.depend()
    }

    fn finished(&self) -> bool {
        self.0.finished()
    }
}

/// [`Execute::execute`] with a receiver a `dyn` can be called through.
trait RunBoxed<'t>: Execute<'t, Output = ()> {
    fn run_boxed(self: Box<Self>);
}

impl<'t, E: Execute<'t, Output = ()>> RunBoxed<'t> for E {
    fn run_boxed(self: Box<Self>) {
        (*self).execute();
    }
}
