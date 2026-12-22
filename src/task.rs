//! One task: [`Execute`]. Needs no allocation, so it is here without the `alloc` feature;
//! the executors that run batches of them ([`Executor`](crate::Executor), `alloc`) are in `exec`.

#[cfg(feature = "alloc")]
use crate::Dependency;

/// One task, living for `'t`, consumed by running it; its output lives at least as long.
pub trait Execute<'t>: Send + 't {
    type Output: Send + 't;

    fn execute(self) -> Self::Output;

    /// Hands out the next thing that must be done before this task; `None` once there is none
    /// left. An executor calls it until `None`, and only then
    /// [`execute`](Execute::execute)s this task. Dependencies must not form a cycle.
    #[cfg(feature = "alloc")]
    #[inline]
    fn depend(&mut self) -> Option<Dependency<'t>> {
        None
    }

    /// Whether the work is done already. An executor does not run a
    /// [`Dependency::Work`] that is finished; the tasks of the batch itself always run, for their
    /// output.
    #[inline]
    fn finished(&self) -> bool {
        false
    }
}

/// A closure is a task: it lives for `'t`, so must what it returns. It depends on nothing.
impl<'t, T: Send + 't, F: FnOnce() -> T + Send + 't> Execute<'t> for F {
    type Output = T;

    #[inline]
    fn execute(self) -> T {
        self()
    }
}
