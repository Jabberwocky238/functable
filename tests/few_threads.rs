//! A pool the system does not give all its threads. Each case runs in a process of its own, whose address space is limited: a pool thread takes 4 MiB of
//! it for its stack.
#![cfg(all(feature = "std", target_os = "linux", not(miri)))]
#![allow(dropping_copy_types)] // numbers nobody needs

use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor};
use std::process::Command;

const ASKED: usize = 1000;
/// Stack of a pool thread.
const STACK: usize = 4 << 20;
/// Set in the limited process.
const LIMITED: &str = "FUNCTABLE_TEST_LIMITED";

/// Runs the test `name` again with at most `kib` of address space; `true` in that process, which is to do the work.
fn limited(name: &str, kib: usize) -> bool {
    if std::env::var_os(LIMITED).is_some() {
        return true;
    }
    let exe = std::env::current_exe().unwrap();
    let out = Command::new("sh")
        .args(["-c", &format!("ulimit -v {kib} && exec \"$0\" --exact {name} --nocapture"), exe.to_str().unwrap()])
        .env(LIMITED, "1")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && text.contains("1 passed"), "{text}{}", String::from_utf8_lossy(&out.stderr));
    false
}

/// Flat and nested: every task is done, whoever does it.
fn works(x: &FixedThreadPoolExecutor) {
    let sum = AtomicU64::new(0);
    let add = |n| {
        x.scope(|e| {
            for i in 0..n {
                let sum = &sum;
                e.execute(move || drop(sum.fetch_add(i, Ordering::Relaxed)), None);
            }
        });
    };
    add(5000);
    x.scope(|e| (0..64).for_each(|_| drop(e.execute(|| add(100), None))));
    assert_eq!(sum.into_inner(), 4999 * 5000 / 2 + 64 * 99 * 50);
}

#[test]
fn a_pool_does_with_the_threads_there_are() {
    if limited("a_pool_does_with_the_threads_there_are", 1 << 20) {
        let x = FixedThreadPoolExecutor::from(NonZeroUsize::new(ASKED).unwrap());
        assert!((2..ASKED).contains(&x.threads()), "{} threads", x.threads());
        works(&x);
    }
}

#[test]
fn without_any_thread_the_caller_does_it_all() {
    if limited("without_any_thread_the_caller_does_it_all", 200 << 10) {
        // Reserves what is left, never touched, until not even one stack fits.
        let full: Vec<Vec<u8>> = core::iter::from_fn(|| {
            let mut v = Vec::new();
            v.try_reserve_exact(STACK).ok().map(|()| v)
        })
        .collect();
        let x = FixedThreadPoolExecutor::from(NonZeroUsize::new(ASKED).unwrap());
        drop(full);
        assert_eq!(x.threads(), 1);
        works(&x);
    }
}
