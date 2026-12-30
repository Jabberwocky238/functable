//! [`FlexibleThreadPoolExecutor`]: it grows when more tasks wait than allowed, never past its upper
//! limit, and shrinks to the lower one.
#![cfg(feature = "std")]
// Numbers nobody needs.
#![allow(dropping_copy_types)]

use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::time::Duration;
use std::panic::catch_unwind;
use std::sync::Barrier;
use std::thread::sleep;
use std::time::Instant;

use functable::{Executor, FlexibleThreadPoolExecutor};

/// Waits until `true`, for a minute at most.
fn until(what: impl Fn() -> bool) {
    let start = Instant::now();
    while !what() {
        assert!(start.elapsed() < Duration::from_secs(60), "waited too long");
        sleep(Duration::from_millis(1));
    }
}

/// Runs `n` tasks that only end once all of them run.
fn all_at_once(x: &FlexibleThreadPoolExecutor, n: usize) {
    let all = Barrier::new(n);
    x.scope(|e| (0..n).for_each(|_| drop(e.execute(|| { all.wait(); }, None))));
}

#[test]
fn starts_with_the_lower_limit() {
    for low in 1..4 {
        let x = FlexibleThreadPoolExecutor::new(low..=6, 0);
        assert_eq!((x.current_threads(), x.threads()), (low, 6));
    }
}

#[test]
fn grows_to_the_upper_limit() {
    for low in [1, 2, 4] {
        let x = FlexibleThreadPoolExecutor::new(low..=4, 0);
        // Hangs unless there are 4 workers.
        all_at_once(&x, 4);
        assert_eq!(x.current_threads(), 4);
    }
}

#[test]
fn never_passes_the_upper_limit() {
    let x = FlexibleThreadPoolExecutor::new(1..=3, 0);
    let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
    x.scope(|e| {
        for _ in 0..60 {
            e.execute(
                || {
                    most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    sleep(Duration::from_millis(1));
                    now.fetch_sub(1, Ordering::SeqCst);
                },
                None,
            );
        }
    });
    assert!(most.into_inner() <= 3);
    assert!(x.current_threads() <= 3);
}

#[test]
fn grows_only_above_the_threshold() {
    let x = FlexibleThreadPoolExecutor::new(2..=3, 5);
    let (started, go) = (AtomicBool::new(false), AtomicBool::new(false));
    x.scope(|e| {
        // Keeps the only pool thread.
        e.execute(
            || {
                started.store(true, Ordering::SeqCst);
                until(|| go.load(Ordering::SeqCst));
            },
            None,
        );
        until(|| started.load(Ordering::SeqCst));
        for _ in 0..5 {
            e.execute(|| (), None);
        }
        // 5 wait: not more than 5.
        assert_eq!(x.current_threads(), 2);
        e.execute(|| (), None);
        assert_eq!(x.current_threads(), 3);
        go.store(true, Ordering::SeqCst);
    });
}

#[test]
fn tasks_that_wait_for_others_do_not_count() {
    let x = FlexibleThreadPoolExecutor::new(2..=3, 0);
    let (started, go) = (AtomicBool::new(false), AtomicBool::new(false));
    x.scope(|e| {
        let first = e.execute(
            || {
                started.store(true, Ordering::SeqCst);
                until(|| go.load(Ordering::SeqCst));
            },
            None,
        );
        until(|| started.load(Ordering::SeqCst));
        let before = x.current_threads();
        for _ in 0..20 {
            e.execute(|| (), Some(vec![first]));
        }
        assert_eq!(x.current_threads(), before);
        go.store(true, Ordering::SeqCst);
    });
}

#[test]
fn shrinks_to_the_lower_limit_and_grows_again() {
    let x = FlexibleThreadPoolExecutor::new(2..=5, 0);
    for _ in 0..if cfg!(miri) { 1 } else { 2 } {
        all_at_once(&x, 5);
        assert_eq!(x.current_threads(), 5);
        until(|| x.current_threads() == 2);
        sleep(Duration::from_millis(1200));
        assert_eq!(x.current_threads(), 2);
    }
    // The seats of those that left are used again.
    all_at_once(&x, 5);
}

/// Threads leave just as tasks come in, and as the pool is dropped.
#[test]
#[cfg(not(miri))] // takes real time
fn no_task_is_lost_while_threads_leave() {
    std::thread::scope(|s| {
        for t in 0..16 {
            s.spawn(move || {
                let x = FlexibleThreadPoolExecutor::new(1..=6, 0);
                for round in 0..3 {
                    all_at_once(&x, 6);
                    sleep(Duration::from_micros(999_500 + 100 * t + 50 * round));
                    let ran = AtomicUsize::new(0);
                    x.scope(|e| (0..200).for_each(|_| drop(e.execute(|| drop(ran.fetch_add(1, Ordering::Relaxed)), None))));
                    assert_eq!(ran.into_inner(), 200);
                }
                all_at_once(&x, 6);
                sleep(Duration::from_micros(999_500 + 100 * t));
            });
        }
    });
}

/// Many small tasks from several callers, nested scopes among them.
#[test]
fn each_task_runs_once() {
    let n = if cfg!(miri) { 20 } else { 5000 };
    for busy in [0, 3, 100] {
        let x = FlexibleThreadPoolExecutor::new(1..=8, busy);
        let ran = AtomicUsize::new(0);
        let add = |n| x.scope(|e| (0..n).for_each(|_| drop(e.execute(|| drop(ran.fetch_add(1, Ordering::Relaxed)), None))));
        std::thread::scope(|s| (0..3).for_each(|_| drop(s.spawn(|| add(n)))));
        x.scope(|e| (0..10).for_each(|_| drop(e.execute(|| add(n / 10), None))));
        assert_eq!(ran.load(Ordering::Relaxed), 4 * n);
    }
}

#[test]
fn limits_that_make_no_sense_panic() {
    assert!(catch_unwind(|| FlexibleThreadPoolExecutor::new(0..=2, 0)).is_err());
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 3..=2;
    assert!(catch_unwind(|| FlexibleThreadPoolExecutor::new(reversed, 0)).is_err());
}
