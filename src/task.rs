//! What an executor runs: [`Executable`].

#[cfg(feature = "std")]
use crate::Scope;

/// One task, consumed by running it. Any closure is one. It leaves its result where whoever needs
/// it looks: in something it borrows, say.
pub trait Executable: Send {
    fn execute(self);

    /// Goes into the scope, to wait for the tasks `depend`. Gives the number it got.
    #[cfg(feature = "std")]
    #[doc(hidden)]
    fn enter<'s>(self, scope: &'s Scope<'s, '_>, depend: &[u32]) -> u32
    where
        Self: Sized + 's,
    {
        scope.add(self, depend)
    }
}

impl<F: FnOnce() + Send> Executable for F {
    #[inline]
    fn execute(self) {
        self();
    }
}
