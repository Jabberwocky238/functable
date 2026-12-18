//! `Executor::split` stores its tasks in an arena (one buffer, a function pointer each) instead of
//! one `Box<dyn FnOnce>` per task. This measures the cost of spawning and running tiny tasks both
//! ways on the calling thread, so only storage and dispatch differ.
//!
//! `cargo test --release --test split -- --ignored --nocapture`

// Timing ratios only: f64 precision is plenty.
#![allow(clippy::cast_precision_loss)]

use std::hint::black_box;
use std::time::Instant;

use functable::{Execute, Executor, Split};

/// Every task on the calling thread, in order.
struct InOrder;

impl Executor for InOrder {
    fn threads(&self) -> usize {
        1
    }

    fn execute<'x, 't, E: Execute<'t>>(&'x self, tasks: Vec<E>) -> Vec<E::Output> {
        tasks.into_iter().map(Execute::execute).collect()
    }
}

/// The previous `Split`: one box per task.
fn split_boxed<'t>(f: impl FnOnce(&mut Vec<Box<dyn FnOnce() + Send + 't>>)) {
    let mut tasks: Vec<Box<dyn FnOnce() + Send + 't>> = Vec::new();
    f(&mut tasks);
    InOrder.execute(tasks);
}

/// `n` tasks, each writing its slot; returns the checksum.
fn arena(out: &mut [u64]) -> u64 {
    InOrder.split(|s: &mut Split<'_>| {
        for (i, o) in out.iter_mut().enumerate() {
            s.spawn(move || *o = i as u64 * 3);
        }
    });
    out.iter().sum()
}

fn boxed(out: &mut [u64]) -> u64 {
    split_boxed(|s| {
        for (i, o) in out.iter_mut().enumerate() {
            s.push(Box::new(move || *o = i as u64 * 3));
        }
    });
    out.iter().sum()
}

#[test]
fn both_agree() {
    let (mut a, mut b) = (vec![0; 1000], vec![0; 1000]);
    assert_eq!(arena(&mut a), boxed(&mut b));
    assert_eq!(a, b);
}

fn time(name: &str, n: usize, reps: usize, run: fn(&mut [u64]) -> u64) -> u128 {
    let mut out = vec![0u64; n];
    let mut best = u128::MAX;
    for _ in 0..7 {
        let t = Instant::now();
        for _ in 0..reps {
            black_box(run(black_box(&mut out)));
        }
        best = best.min(t.elapsed().as_nanos());
    }
    let per_task = best as f64 / (n * reps) as f64;
    println!("{name:<7} n = {n:>6}   {per_task:>6.2} ns / task");
    best
}

#[test]
#[ignore = "timing; run with --release -- --ignored --nocapture"]
fn split_timing() {
    for (n, reps) in [(8, 200_000), (64, 30_000), (1_000, 2_000), (100_000, 20)] {
        time("arena", n, reps, arena);
        time("boxed", n, reps, boxed);
    }
}
