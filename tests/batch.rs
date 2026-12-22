//! An executor's batch behind a one-word handle: it lives on the caller's stack with its vtable
//! in front (`Virtual`), and threads reach it through an `AtomicPtr` (`Thin::into_raw`).

use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use functable::{Thin, Virtual, vtable};

/// A batch of tasks, whatever their type.
#[vtable]
trait Batch: Send + Sync {
    /// Takes and runs one task; `false` when none is left.
    fn help(&self) -> bool;
}

struct Squares<'t> {
    next: AtomicUsize,
    out: &'t [AtomicUsize],
}

impl Batch for Squares<'_> {
    fn help(&self) -> bool {
        let i = self.next.fetch_add(1, Ordering::Relaxed);
        let Some(o) = self.out.get(i) else { return false };
        o.store(i * i, Ordering::Relaxed);
        true
    }
}

#[test]
fn threads_reach_a_batch_on_the_stack() {
    let out: Vec<AtomicUsize> = (0..100).map(|_| AtomicUsize::new(0)).collect();
    let listed = AtomicPtr::<()>::new(ptr::null_mut());
    let batch: Virtual<'_, BatchVtable, _> = Virtual::new(Squares { next: AtomicUsize::new(0), out: &out });
    listed.store(batch.thin().into_raw().as_ptr(), Ordering::Release);
    std::thread::scope(|s| {
        for _ in 0..3 {
            s.spawn(|| {
                let raw = NonNull::new(listed.load(Ordering::Acquire)).expect("listed before the threads start");
                // SAFETY: from `into_raw` of a `Thin<BatchVtable>`; `batch` outlives the scope.
                let batch: Thin<'_, BatchVtable> = unsafe { Thin::from_raw(raw) };
                while batch.help() {}
            });
        }
    });
    assert!(out.iter().enumerate().all(|(i, o)| o.load(Ordering::Relaxed) == i * i));
}
