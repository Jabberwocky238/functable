//! [`Executor::scope`]: every task runs once, after those it waits for, on one thread and on many.
#![cfg(feature = "std")]
// Numbers nobody needs.
#![allow(dropping_copy_types)]

use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Barrier};

use functable::{ExecBatch, Executable, Executor, FixedThreadPoolExecutor, Scope, SingleThreadExecutor};

fn pool(threads: usize) -> FixedThreadPoolExecutor {
    FixedThreadPoolExecutor::from(NonZeroUsize::new(threads).unwrap())
}

const fn few(miri: usize, else_: usize) -> usize {
    if cfg!(miri) { miri } else { else_ }
}

/// What ran, and how often.
struct Ran(Vec<AtomicU32>);

impl Ran {
    fn new(n: usize) -> Self {
        Self((0..n).map(|_| AtomicU32::new(0)).collect())
    }

    fn run(&self, i: usize) {
        self.0[i].fetch_add(1, Ordering::Relaxed);
    }

    fn has(&self, i: usize) -> bool {
        self.0[i].load(Ordering::Relaxed) == 1
    }

    fn all_once(self) {
        assert!(self.0.into_iter().all(|r| r.into_inner() == 1));
    }
}

/// `check` on one thread and on pools of 1, 2, 4 and 8.
macro_rules! on_all {
    ($check:expr) => {{
        $check(&SingleThreadExecutor);
        for threads in [1, 2, 4, 8] {
            $check(&pool(threads));
        }
    }};
}

#[test]
fn the_former_name_still_works() {
    let x: FixedThreadPoolExecutor = functable::MultiThreadExecutor::from(NonZeroUsize::new(2).unwrap());
    assert_eq!(x.threads(), 2);
}

#[test]
fn numbers_count_up_and_each_task_runs_once() {
    fn check(x: &impl Executor) {
        for n in [0, 1, 63, 64, 65, few(200, 20_000)] {
            let ran = Ran::new(n);
            let ids = x.scope(|e| {
                let ran = &ran;
                (0..n).map(|i| e.execute(move || ran.run(i), None)).collect::<Vec<_>>()
            });
            assert!(ids.into_iter().map(|id| id as usize).eq(0..n));
            ran.all_once();
        }
    }
    on_all!(check);
}

#[test]
fn one_task_is_done_on_return() {
    fn check(x: &impl Executor) {
        let mut out = 0;
        assert_eq!(x.execute(|| out = 7), 0);
        assert_eq!(out, 7);
    }
    on_all!(check);
}

/// Closures of any size and alignment, dropped once each.
#[test]
fn closures_of_any_shape() {
    #[repr(align(64))]
    struct Wide(u64);
    fn check(x: &impl Executor) {
        let held = Arc::new(5u64);
        let sum = AtomicUsize::new(0);
        x.scope(|e| {
            let sum = &sum;
            let add = move |n: u64| drop(sum.fetch_add(usize::try_from(n).unwrap(), Ordering::Relaxed));
            for _ in 0..100 {
                let (one, big, wide) = (Arc::clone(&held), [1u64; 20], Wide(3));
                e.execute(|| (), None);
                e.execute(move || add(*one), None);
                // With the reference in `add`: as much as an entry has room for, and more.
                let (one, two, fits, over) = (Arc::clone(&held), Arc::clone(&held), [1u64; 4], [1u64; 5]);
                e.execute(move || add(fits.iter().sum::<u64>() + *one), None);
                e.execute(move || add(over.iter().sum::<u64>() + *two), None);
                let one = Arc::clone(&held);
                e.execute(move || add(big.iter().sum::<u64>() + *one), None);
                e.execute(move || {
                    let wide = &wide;
                    assert_eq!(core::ptr::from_ref(wide).addr() % 64, 0);
                    add(wide.0);
                }, None);
            }
        });
        assert_eq!(sum.into_inner(), 100 * (5 + 4 + 5 + 5 + 5 + 20 + 5 + 3));
        assert_eq!(Arc::strong_count(&held), 1);
    }
    on_all!(check);
}

/// Each waits for up to three before it: near ones, which often run just then, and far ones.
#[test]
fn a_task_runs_after_those_it_waits_for() {
    fn check(x: &impl Executor) {
        let n = few(150, 20_000);
        let ran = Ran::new(n);
        let waits = |i: usize| [1, 2, i / 2 + 1].into_iter().filter(move |&back| back <= i && i % 7 != 0).map(move |back| i - back);
        x.scope(|e| {
            for i in 0..n {
                let ran = &ran;
                let task = move || {
                    assert!(waits(i).all(|w| ran.has(w)), "{i} came too early");
                    ran.run(i);
                };
                e.execute(task, Some(waits(i).map(|w| u32::try_from(w).unwrap()).collect()));
            }
        });
        ran.all_once();
    }
    on_all!(check);
}

/// One at a time, in order, through numbers alone.
#[test]
fn a_chain_runs_in_order() {
    fn check(x: &impl Executor) {
        let n = few(150, 20_000);
        // Not atomic in effect: only right if no two run at once.
        let at = AtomicUsize::new(0);
        x.scope(|e| {
            let mut last: Option<u32> = None;
            for i in 0..n {
                let at = &at;
                let step = move || {
                    assert_eq!(at.load(Ordering::Relaxed), i);
                    at.store(i + 1, Ordering::Relaxed);
                };
                last = Some(e.execute(step, last.map(|l| vec![l])));
            }
        });
        assert_eq!(at.into_inner(), n);
    }
    on_all!(check);
}

/// Many wait for one that is still running, and one for many.
#[test]
fn fan_out_and_in() {
    let x = pool(8);
    for _ in 0..few(3, 300) {
        let (first, middle) = (AtomicBool::new(false), AtomicUsize::new(0));
        let last = AtomicUsize::new(0);
        x.scope(|e| {
            let a = e.execute(|| first.store(true, Ordering::Relaxed), None);
            let all: Vec<_> = (0..100)
                .map(|_| {
                    let task = || {
                        assert!(first.load(Ordering::Relaxed));
                        middle.fetch_add(1, Ordering::Relaxed);
                    };
                    e.execute(task, Some(vec![a]))
                })
                .collect();
            e.execute(|| last.store(middle.load(Ordering::Relaxed), Ordering::Relaxed), Some(all));
        });
        assert_eq!(last.into_inner(), 100);
    }
}

/// A tree whose node `i` has the children `i * wide + 1 ..= i * wide + wide`, added by the node.
fn tree<'s>(e: &'s Scope<'s, '_>, ran: &'s Ran, wide: usize, i: usize) {
    ran.run(i);
    for c in (i * wide + 1..=i * wide + wide).filter(|&c| c < ran.0.len()) {
        e.execute(move || tree(e, ran, wide, c), None);
    }
}

#[test]
fn tasks_add_tasks() {
    fn check(x: &impl Executor) {
        for (wide, n) in [(1, few(100, 5000)), (2, few(150, 50_000)), (100, few(150, 50_000))] {
            let ran = Ran::new(n);
            x.scope(|e| drop(e.execute(|| tree(e, &ran, wide, 0), None)));
            ran.all_once();
        }
    }
    on_all!(check);
}

/// Tasks added by tasks wait for others added by other threads meanwhile.
#[test]
fn threads_add_and_wait_at_once() {
    let x = pool(8);
    let n = few(8, 200);
    for _ in 0..few(1, 20) {
        let (done, late) = (AtomicUsize::new(0), AtomicUsize::new(0));
        x.scope(|e| {
            let (done, late) = (&done, &late);
            let first = e.execute(move || drop(done.fetch_add(1, Ordering::Relaxed)), None);
            for _ in 0..n {
                e.execute(move || {
                    let mut last = first;
                    for _ in 0..20 {
                        let task = move || {
                            assert!(done.load(Ordering::Relaxed) > 0);
                            late.fetch_add(1, Ordering::Relaxed);
                        };
                        last = e.execute(task, Some(vec![first, last]));
                    }
                }, None);
            }
        });
        assert_eq!(late.into_inner(), n * 20);
    }
}

/// Nobody waits for the tasks they added: the stack stays as it is, however long the chain.
#[test]
fn a_long_chain_takes_no_stack() {
    fn next<'s>(e: &'s Scope<'s, '_>, left: usize) {
        if left > 0 {
            e.execute(move || next(e, left - 1), None);
        }
    }
    pool(4).scope(|e| next(e, few(200, 1_000_000)));
}

fn meet(others: &Barrier) {
    others.wait();
}

/// The tasks wait for each other, so all must run at the same time, one of them on the caller.
#[test]
fn tasks_run_beside_each_other() {
    for threads in [2, 4, 8] {
        let x = pool(threads);
        for _ in 0..few(2, 200) {
            let wait = Barrier::new(threads);
            x.scope(|e| (0..threads).for_each(|_| drop(e.execute(|| meet(&wait), None))));
            // Added by a task, and by one that others waited for.
            x.scope(|e| {
                let wait = &wait;
                let a = e.execute(|| (), None);
                (0..threads).for_each(|_| drop(e.execute(move || meet(wait), Some(vec![a]))));
            });
            x.scope(|e| {
                let wait = &wait;
                e.execute(move || (0..threads).for_each(|_| drop(e.execute(move || meet(wait), None))), None);
            });
        }
    }
}

/// Pauses between scopes let the threads fall asleep, so waking them is what is tried here.
#[test]
#[cfg(not(miri))]
fn sleeping_threads_wake() {
    let x = pool(4);
    for i in 0..200 {
        std::thread::sleep(std::time::Duration::from_micros(i % 5 * 50));
        let wait = Barrier::new(4);
        x.scope(|e| (0..4).for_each(|_| drop(e.execute(|| meet(&wait), None))));
    }
}

/// Callers at once, and scopes in tasks: a thread that waits runs tasks of its own scope only.
#[test]
fn many_callers_and_nested_scopes() {
    fn nest(x: &FixedThreadPoolExecutor, depth: usize, leaves: &AtomicUsize) {
        if depth == 0 {
            leaves.fetch_add(1, Ordering::Relaxed);
        } else {
            x.scope(|e| (0..3).for_each(|_| drop(e.execute(|| nest(x, depth - 1, leaves), None))));
        }
    }
    let x = pool(4);
    std::thread::scope(|s| {
        for _ in 0..few(2, 12) {
            s.spawn(|| {
                for _ in 0..few(1, 20) {
                    let leaves = AtomicUsize::new(0);
                    nest(&x, few(2, 5), &leaves);
                    assert_eq!(leaves.into_inner(), 3usize.pow(u32::try_from(few(2, 5)).unwrap()));
                }
            });
        }
    });
}

/// Threads of the caller's own add to one scope.
#[test]
fn other_threads_add_too() {
    fn check(x: &impl Executor) {
        let ran = Ran::new(few(100, 8000));
        x.scope(|e| {
            let ran = &ran;
            let n = ran.0.len() / 4;
            std::thread::scope(|s| {
                for t in 0..4 {
                    s.spawn(move || (0..n).for_each(|i| drop(e.execute(move || ran.run(t * n + i), None))));
                }
            });
        });
        ran.all_once();
    }
    on_all!(check);
}

/// Those that wait for one that panicked are dropped, not run, and so are those that wait for
/// them; the others run. Then the panic goes on, and the pool still works.
#[test]
fn a_panic_reaches_the_caller() {
    fn check(x: &impl Executor) {
        let held = Arc::new(());
        let ran = Ran::new(100);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            x.scope(|e| {
                for i in 0..100u32 {
                    let (ran, held) = (&ran, Arc::clone(&held));
                    let task = move || {
                        assert_eq!(*held, ());
                        assert!(i != 50, "fifty");
                        ran.run(i as usize);
                    };
                    // 50 <- 60 <- 70 ...
                    e.execute(task, (i > 50 && i % 10 == 0).then(|| vec![i - 10]));
                }
            });
        }));
        assert_eq!(panic.unwrap_err().downcast_ref::<&str>(), Some(&"fifty"));
        assert_eq!(Arc::strong_count(&held), 1);
        assert!((0..100).all(|i| ran.has(i) != (i >= 50 && i % 10 == 0)));
        numbers(x);
    }
    fn numbers(x: &impl Executor) {
        let ran = Ran::new(100);
        x.scope(|e| (0..100).for_each(|i| drop(e.execute({ let ran = &ran; move || ran.run(i) }, None))));
        ran.all_once();
    }
    on_all!(check);
}

/// The closure's own panic comes after its tasks are done: they may borrow what it unwinds.
#[test]
fn a_panic_of_the_closure_waits_for_the_tasks() {
    fn check(x: &impl Executor) {
        let ran = Ran::new(500);
        let panic = catch_unwind(AssertUnwindSafe(|| {
            x.scope(|e| {
                let ran = &ran;
                (0..500).for_each(|i| drop(e.execute(move || ran.run(i), None)));
                panic!("closure");
            })
        }));
        assert_eq!(panic.unwrap_err().downcast_ref::<&str>(), Some(&"closure"));
        ran.all_once();
    }
    on_all!(check);
}

/// Depending on a number not given yet panics where the task is added, and the task never was.
/// Naming one twice is fine.
#[test]
fn waiting_for_a_later_task_panics() {
    fn check(x: &impl Executor) {
        let (before, after) = (AtomicBool::new(false), AtomicBool::new(false));
        x.scope(|e| {
            let a = e.execute(|| before.store(true, Ordering::Relaxed), None);
            let bad = catch_unwind(AssertUnwindSafe(|| e.execute(|| unreachable!(), Some(vec![a, 1]))));
            assert_eq!(bad.unwrap_err().downcast_ref::<String>().unwrap(), "a task depends on task 1, which is not there yet");
            assert_eq!(e.execute(|| after.store(before.load(Ordering::Relaxed), Ordering::Relaxed), Some(vec![a, a])), 1);
        });
        assert!(after.into_inner());
    }
    on_all!(check);
}

/// A type of its own may be a task.
#[test]
fn a_type_may_be_a_task() {
    struct Step<'a>(&'a AtomicUsize);
    impl Executable for Step<'_> {
        fn execute(self) {
            assert_eq!(self.0.fetch_add(1, Ordering::Relaxed), 2);
        }
    }
    fn check(x: &impl Executor) {
        let n = AtomicUsize::new(0);
        x.scope(|e| {
            let add = || drop(n.fetch_add(1, Ordering::Relaxed));
            let waits = vec![e.execute(add, None), e.execute(add, None)];
            e.execute(Step(&n), Some(waits));
        });
        assert_eq!(n.into_inner(), 3);
    }
    on_all!(check);
}

/// Numbers follow each other, whoever adds meanwhile; places inside the batch keep their order.
#[test]
fn a_batch_enters_at_once() {
    fn check(x: &impl Executor) {
        for n in [0, 1, 63, 64, 65, few(130, 5000)] {
            let ran = Ran::new(4 * n);
            x.scope(|e| {
                let ran = &ran;
                for t in 0..4 {
                    e.execute(
                        move || {
                            e.execute(|| (), None);
                            let mut batch = ExecBatch::new();
                            let mut added = Vec::new();
                            for i in 0..n {
                                let waits = [1, i / 2 + 1].into_iter().filter(|&back| back <= i && i % 5 != 0).map(|back| i - back);
                                let ran_on: Vec<_> = waits.collect();
                                let on = ran_on.iter().map(|&w| added[w]).collect();
                                added.push(batch.add(
                                    move || {
                                        assert!(ran_on.iter().all(|&w| ran.has(t * n + w)), "{i} came too early");
                                        ran.run(t * n + i);
                                    },
                                    Some(on),
                                ));
                            }
                            e.execute(batch, None);
                        },
                        None,
                    );
                }
            });
            ran.all_once();
        }
    }
    on_all!(check);
}

/// A batch depends on tasks of the scope, some still running: all of it, and one task alone, which
/// depends on others of the batch too. Later tasks depend on those of the batch.
#[test]
fn a_batch_between_others() {
    let x = pool(8);
    let n = if cfg!(miri) { 70 } else { 150 };
    for _ in 0..few(2, 300) {
        let (before, inside, after) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let lone = AtomicBool::new(false);
        x.scope(|e| {
            let firsts = (0..3).map(|_| e.execute(|| drop(before.fetch_add(1, Ordering::Relaxed)), None)).collect();
            let mut batch = ExecBatch::new();
            let (before, inside, lone) = (&before, &inside, &lone);
            let alone = e.execute(|| lone.store(true, Ordering::Relaxed), None);
            let mut last: Option<u32> = None;
            for i in 0..n {
                let task = move || {
                    assert_eq!(before.load(Ordering::Relaxed), 3);
                    assert!(i % 3 == 0 || lone.load(Ordering::Relaxed));
                    inside.fetch_add(1, Ordering::Relaxed);
                };
                last = Some(batch.add(
                    task,
                    match i % 3 {
                        0 => None,
                        1 => Some(vec![alone]),
                        _ => Some(vec![last.unwrap(), alone, last.unwrap()]),
                    },
                ));
            }
            let first = e.execute(batch, Some(firsts));
            let all = (first..first + n).collect();
            e.execute(|| after.store(inside.load(Ordering::Relaxed), Ordering::Relaxed), Some(all));
        });
        assert_eq!(after.into_inner(), n as usize);
    }
}

/// Alone on an executor, never entered, refused, and as a task inside another batch.
#[test]
fn a_batch_elsewhere() {
    fn check(x: &impl Executor) {
        let (held, n) = (Arc::new([1; 9]), AtomicUsize::new(0));
        let batch = || {
            let mut batch = ExecBatch::new();
            let mut last: Option<u32> = None;
            for _ in 0..10 {
                let (held, n) = (Arc::clone(&held), &n);
                last = Some(batch.add(move || drop(n.fetch_add(held[0], Ordering::Relaxed)), last.map(|l| vec![l])));
            }
            batch
        };
        x.execute(batch());
        assert_eq!(n.load(Ordering::Relaxed), 10);
        drop(batch());
        assert!(catch_unwind(AssertUnwindSafe(|| x.scope(|e| e.execute(batch(), Some(vec![0]))))).is_err());
        assert_eq!(n.load(Ordering::Relaxed), 10);
        // One task alone depends on a number that is not there.
        let mut refused = batch();
        refused.add(|| (), Some(vec![0]));
        assert!(catch_unwind(AssertUnwindSafe(|| x.scope(|e| e.execute(refused, None)))).is_err());
        assert_eq!(n.load(Ordering::Relaxed), 10);
        let mut outer = batch();
        let inner = outer.add(batch(), None);
        assert!(catch_unwind(AssertUnwindSafe(|| outer.add(|| (), Some(vec![inner + 1])))).is_err());
        x.execute(outer);
        assert_eq!(n.load(Ordering::Relaxed), 30);
        assert_eq!(Arc::strong_count(&held), 1);
    }
    on_all!(check);
}
