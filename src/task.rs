//! One task: [`Execute`]. Needs no allocation, so it is here without the `alloc` feature;
//! the executors that run batches of them ([`Executor`](crate::Executor), `alloc`) are in `exec`.

/// One task, living for `'t`, consumed by running it; its output lives at least as long.
pub trait Execute<'t>: Send + 't {
    type Output: Send + 't;

    fn execute(self) -> Self::Output;
}

/// A closure is a task: it lives for `'t`, so must what it returns.
impl<'t, T: Send + 't, F: FnOnce() -> T + Send + 't> Execute<'t> for F {
    type Output = T;

    #[inline]
    fn execute(self) -> T {
        self()
    }
}
