//! `Executor::split` stores its tasks in an arena: the first 512 bytes of closures on the stack,
//! one function pointer each, the entry list handed to the executor as is. This measures the
//! cost of spawning and running tiny tasks on the calling thread.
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

/// `out.len()` tasks, each writing its slot; returns the checksum.
fn arena(out: &mut [u64]) -> u64 {
    InOrder.split(|s: &mut Split<'_>| {
        for (i, o) in out.iter_mut().enumerate() {
            s.spawn(move || *o = i as u64 * 3);
        }
    });
    out.iter().sum()
}

#[test]
fn every_task_runs() {
    let mut out = vec![0; 1000];
    assert_eq!(arena(&mut out), 3 * 999 * 1000 / 2);
}

#[test]
#[ignore = "timing; run with --release -- --ignored --nocapture"]
fn split_timing() {
    for (n, reps) in [(8, 200_000), (64, 30_000), (1_000, 2_000), (100_000, 20)] {
        let mut out = vec![0u64; n];
        let mut best = u128::MAX;
        for _ in 0..7 {
            let t = Instant::now();
            for _ in 0..reps {
                black_box(arena(black_box(&mut out)));
            }
            best = best.min(t.elapsed().as_nanos());
        }
        let per_task = best as f64 / (n * reps) as f64;
        println!("n = {n:>6}   {per_task:>6.2} ns / task");
    }
}
