//! What tasks cost on the pool, by the number of threads.
//! `cargo bench --features std --bench parallel`
// Ratios only; numbers nobody needs.
#![allow(clippy::cast_precision_loss, dropping_copy_types)]

use core::num::NonZeroUsize;
use functable::{ExecBatch, Executor, FixedThreadPoolExecutor, FlexibleThreadPoolExecutor, Scope};
use std::hint::black_box;
use std::time::Instant;

fn pools() -> impl Iterator<Item = FixedThreadPoolExecutor> {
    let cpus = std::thread::available_parallelism().unwrap().get();
    [1, 2, 4, 8, 16, 32, 64].into_iter().filter(move |&n| n <= cpus).map(|n| FixedThreadPoolExecutor::from(NonZeroUsize::new(n).unwrap()))
}

/// The best of 5, per task, with so many callers at once.
fn time(callers: usize, tasks: usize, call: impl Fn() + Sync) -> f64 {
    let best = (0..5).map(|_| {
        let t = Instant::now();
        std::thread::scope(|s| {
            (1..callers).for_each(|_| drop(s.spawn(&call)));
            call();
        });
        t.elapsed().as_nanos()
    });
    best.min().unwrap() as f64 / (callers * tasks) as f64
}

fn work(n: u32) {
    black_box((0..n).fold(1u64, |a, i| black_box(a ^ u64::from(i))));
}

/// 30 000 tasks, empty or of about 0.5 µs.
fn pool_timing() {
    const N: u32 = 30_000;
    let pools: Vec<_> = pools().collect();
    print!("ns / task{:>18}", "      threads:");
    for x in &pools {
        print!("{:>8}", x.threads());
    }
    println!();
    for (size, callers, batched) in [(0, 1, false), (0, 1, true), (2_000, 1, false), (2_000, 1, true), (2_000, 8, false), (2_000, 8, true)] {
        for shape in ["free", "tree", "layers of 100", "chain"] {
            print!("work {size:>5} x{callers} {shape:<14}{}", if batched { "batch" } else { "each " });
            for x in &pools {
                let ns = time(callers, N as usize, || {
                    x.scope(|e| {
                        let mut batch = ExecBatch::new();
                        let mut ids = Vec::with_capacity(N as usize);
                        for i in 0..N {
                            let on = match shape {
                                "chain" => i.checked_sub(1),
                                "tree" => i.checked_sub(1).map(|i| i / 2),
                                "layers of 100" => i.checked_sub(100),
                                _ => None,
                            };
                            let depend = on.map(|on| vec![ids[on as usize]]);
                            ids.push(if batched { batch.add(move || work(size), depend) } else { e.execute(move || work(size), depend) });
                        }
                        e.execute(batch, None);
                    });
                });
                print!("{ns:>8.1}");
            }
            println!();
        }
    }
}

/// A binary tree of 2^13 leaves of about 0.5 µs, per leaf: a scope at each level, by one caller and
/// by 8 at once; and the same tree in one scope, with tasks that add tasks.
fn nested_timing() {
    const DEPTH: u32 = 13;
    fn split(x: &FixedThreadPoolExecutor, depth: u32) {
        if depth == 0 {
            return work(2_000);
        }
        x.scope(|e| (0..2).for_each(|_| drop(e.execute(move || split(x, depth - 1), None))));
    }
    fn grow<'s>(e: &'s Scope<'s, '_>, depth: u32) {
        if depth == 0 {
            return work(2_000);
        }
        (0..2).for_each(|_| drop(e.execute(move || grow(e, depth - 1), None)));
    }
    println!("ns / leaf   nested   nested x8   growing");
    for x in pools() {
        let leaves = 1 << DEPTH;
        let nested = [1, 8].map(|callers| time(callers, leaves, || split(&x, DEPTH)));
        let growing = time(1, leaves, || x.scope(|e| grow(e, DEPTH)));
        println!("threads {:>3} {:>8.1} {:>8.1} {growing:>8.1}", x.threads(), nested[0], nested[1]);
    }
}

/// Scopes of a few empty tasks.
fn small_timing() {
    println!("ns / task, tasks per scope: 1      8     64    1000");
    for x in pools() {
        print!("threads {:>3}                ", x.threads());
        for n in [1, 8, 64, 1000] {
            let reps = 20_000 / n;
            print!("{:>7.1}", time(1, n * reps, || (0..reps).for_each(|_| x.scope(|e| (0..n).for_each(|i| drop(e.execute(move || drop(black_box(i)), None)))))));
        }
        println!();
    }
}

/// 30 000 empty tasks that own so many words.
fn closure_timing() {
    fn of<const WORDS: usize>(x: &FixedThreadPoolExecutor) -> f64 {
        const N: usize = 30_000;
        time(1, N, || {
            x.scope(|e| {
                for i in 0..N as u64 {
                    let owned = [i; WORDS];
                    e.execute(move || drop(black_box(owned)), None);
                }
            });
        })
    }
    println!("ns / task, bytes per closure: 8     24     48     64    256");
    for x in pools() {
        println!("threads {:>3}               {:>7.1}{:>7.1}{:>7.1}{:>7.1}{:>7.1}", x.threads(), of::<1>(&x), of::<3>(&x), of::<6>(&x), of::<8>(&x), of::<32>(&x));
    }
}

/// The fixed pool against the flexible one, both with one worker per CPU at most: all there from the
/// start, and grown from 1; tasks empty and of about 0.5 µs. Then what it takes to grow: a new pool
/// each time, 1000 tasks of about 20 µs.
fn flexible_timing() {
    fn free(x: &(impl Executor + Sync), size: u32) -> f64 {
        const N: usize = 30_000;
        time(1, N, || x.scope(|e| (0..N).for_each(|_| drop(e.execute(move || work(size), None)))))
    }
    fn new<X: Executor>(pool: impl Fn() -> X + Sync) -> f64 {
        const N: usize = 1000;
        time(1, N, || pool().scope(|e| (0..N).for_each(|_| drop(e.execute(|| work(80_000), None)))))
    }
    let cpus = std::thread::available_parallelism().unwrap();
    let n = cpus.get();
    println!("ns / task               empty  0.5 µs  new pool, 20 µs");
    let x = FixedThreadPoolExecutor::from(cpus);
    println!("fixed               {:>9.1}{:>8.1}{:>17.1}", free(&x, 0), free(&x, 2_000), new(|| FixedThreadPoolExecutor::from(cpus)));
    drop(x);
    for (low, busy) in [(n, 0), (1, 0), (1, 8), (1, 64)] {
        let pool = || FlexibleThreadPoolExecutor::new(low..=n, busy);
        let x = pool();
        println!("{:<20}{:>9.1}{:>8.1}{:>17.1}", format!("{low}..={n}, busy {busy}"), free(&x, 0), free(&x, 2_000), new(pool));
    }
}

/// Only `cargo bench` times. `cargo test` has nothing to do here: `tests/` checks the executors.
fn main() {
    if std::env::args().any(|a| a == "--bench") {
        pool_timing();
        nested_timing();
        small_timing();
        closure_timing();
        flexible_timing();
    }
}
