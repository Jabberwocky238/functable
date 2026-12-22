//! A pool the system does not give all its threads. Each case runs in a process of its own, whose address space is limited: a pool thread takes 256 MiB of
//! it for its stack.
#![cfg(all(feature = "std", target_os = "linux", not(miri)))]

use core::num::NonZeroUsize;
use functable::{Executor, MultiThreadExecutor};
use std::process::Command;

const ASKED: usize = 1000;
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

/// Flat, nested and delivered in order: every task is done, whoever does it.
fn works(x: &MultiThreadExecutor) {
    let squares = |n: u64| (0..n).map(|i| move || i * i).collect::<Vec<_>>();
    let want: Vec<u64> = (0..5000).map(|i| i * i).collect();
    assert_eq!(x.execute(squares(5000)), want);
    let mut got = Vec::new();
    x.execute_ordered(squares(5000), |v| got.push(v));
    assert_eq!(got, want);
    let nested: Vec<_> = (0..64).map(|_| move || x.execute(squares(100)).iter().sum::<u64>()).collect();
    assert_eq!(x.execute(nested), [want[..100].iter().sum::<u64>(); 64]);
}

#[test]
fn a_pool_does_with_the_threads_there_are() {
    if limited("a_pool_does_with_the_threads_there_are", 4 << 20) {
        let x = MultiThreadExecutor::from(NonZeroUsize::new(ASKED).unwrap());
        assert!((2..ASKED).contains(&x.threads()), "{} threads", x.threads());
        works(&x);
    }
}

#[test]
fn without_any_thread_the_caller_does_it_all() {
    if limited("without_any_thread_the_caller_does_it_all", 200 << 10) {
        let x = MultiThreadExecutor::from(NonZeroUsize::new(ASKED).unwrap());
        assert_eq!(x.threads(), 1);
        works(&x);
    }
}
