#![cfg(feature = "std")]

use core::num::NonZeroUsize;
use core::sync::atomic::{AtomicUsize, Ordering};
use functable::{After, Executor, MultiThreadExecutor, SingleThreadExecutor};

/// Miri has one CPU by default, which would leave the pool without threads.
fn pool() -> MultiThreadExecutor {
    NonZeroUsize::new(4).map_or_else(MultiThreadExecutor::default, MultiThreadExecutor::from)
}

#[test]
fn outputs_in_task_order() {
    let x = pool();
    let tasks: Vec<_> = (0..1000u64).map(|i| move || i * i).collect();
    assert_eq!(x.execute(tasks), (0..1000u64).map(|i| i * i).collect::<Vec<_>>());
}

#[test]
fn nested_calls_split_further() {
    let x = pool();
    let outer: Vec<_> = (0..16u64)
        .map(|i| {
            let x = &x;
            move || x.execute((0..64u64).map(|j| move || i * 100 + j).collect::<Vec<_>>()).iter().sum::<u64>()
        })
        .collect();
    let want: Vec<u64> = (0..16u64).map(|i| (0..64u64).map(|j| i * 100 + j).sum()).collect();
    assert_eq!(x.execute(outer), want);
}

#[test]
fn tasks_borrow_from_the_caller() {
    let x = pool();
    let data: Vec<u32> = (0..10_000).collect();
    let seen = AtomicUsize::new(0);
    let tasks: Vec<_> = data
        .chunks(100)
        .map(|c| {
            let seen = &seen;
            move || {
                seen.fetch_add(c.len(), Ordering::Relaxed);
                c.iter().map(|v| u64::from(*v)).sum::<u64>()
            }
        })
        .collect();
    let total: u64 = x.execute(tasks).into_iter().sum();
    assert_eq!(total, (0..10_000u64).sum());
    assert_eq!(seen.into_inner(), 10_000);
}

#[test]
fn a_task_panic_reaches_the_caller() {
    let x = pool();
    let tasks: Vec<Box<dyn FnOnce() -> u32 + Send>> = (0..8u32).map(|i| Box::new(move || if i == 5 { panic!("five") } else { i }) as Box<dyn FnOnce() -> u32 + Send>).collect();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| x.execute(tasks)));
    assert_eq!(*r.unwrap_err().downcast::<&str>().unwrap(), "five");
    // The pool still works after.
    assert_eq!(x.execute(vec![|| 1, || 2]), vec![1, 2]);
}

#[test]
fn single_and_multi_agree() {
    let tasks = || (0..100u32).map(|i| move || i.wrapping_mul(2_654_435_761)).collect::<Vec<_>>();
    assert_eq!(SingleThreadExecutor.execute(tasks()), pool().execute(tasks()));
}

#[test]
fn ordered_streams_in_task_order() {
    let x = pool();
    // Early tasks are slow, so later ones finish first; the callback still sees task order.
    let tasks: Vec<_> = (0..200u64)
        .map(|i| {
            move || {
                if i % 50 == 0 {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                i * 3
            }
        })
        .collect();
    let mut seen = Vec::new();
    x.execute_ordered(tasks, |o| seen.push(o));
    assert_eq!(seen, (0..200u64).map(|i| i * 3).collect::<Vec<_>>());
}

#[test]
fn ordered_delivers_before_the_batch_ends() {
    use std::sync::atomic::AtomicBool;
    let x = pool();
    // The last task waits until the callback has seen the first output: only streaming finishes.
    // Not on the caller's thread, which runs the callback and may take this task itself.
    let caller = std::thread::current().id();
    let first_seen = AtomicBool::new(false);
    let tasks: Vec<Box<dyn FnOnce() -> u32 + Send + '_>> = (0..4u32)
        .map(|i| {
            let first_seen = &first_seen;
            Box::new(move || {
                if i == 3 && std::thread::current().id() != caller {
                    let start = std::time::Instant::now();
                    while !first_seen.load(Ordering::Acquire) {
                        assert!(start.elapsed() < std::time::Duration::from_secs(10), "callback never ran before the batch ended");
                        std::thread::sleep(std::time::Duration::from_micros(100));
                    }
                }
                i
            }) as Box<dyn FnOnce() -> u32 + Send + '_>
        })
        .collect();
    let mut seen = Vec::new();
    x.execute_ordered(tasks, |o| {
        first_seen.store(true, Ordering::Release);
        seen.push(o);
    });
    assert_eq!(seen, [0, 1, 2, 3]);
}

#[test]
fn ordered_with_subtasks() {
    let x = pool();
    let outer: Vec<_> = (0..16u64)
        .map(|i| {
            let x = &x;
            move || x.execute((0..64u64).map(|j| move || i * 100 + j).collect::<Vec<_>>()).iter().sum::<u64>()
        })
        .collect();
    let mut seen = Vec::new();
    x.execute_ordered(outer, |o| seen.push(o));
    assert_eq!(seen, (0..16u64).map(|i| (0..64u64).map(|j| i * 100 + j).sum()).collect::<Vec<u64>>());
}

#[test]
fn ordered_panic_stops_and_reaches_the_caller() {
    let x = pool();
    let tasks: Vec<Box<dyn FnOnce() -> u32 + Send>> = (0..8u32).map(|i| Box::new(move || if i == 5 { panic!("five") } else { i }) as Box<dyn FnOnce() -> u32 + Send>).collect();
    let mut seen = Vec::new();
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| x.execute_ordered(tasks, |o| seen.push(o))));
    assert_eq!(*r.unwrap_err().downcast::<&str>().unwrap(), "five");
    assert_eq!(seen, [0, 1, 2, 3, 4]);
    assert_eq!(x.execute(vec![|| 1, || 2]), vec![1, 2]);
}

#[test]
fn ordered_single_matches() {
    let mut a = Vec::new();
    SingleThreadExecutor.execute_ordered((0..10u32).map(|i| move || i + 1).collect::<Vec<_>>(), |o| a.push(o));
    assert_eq!(a, (1..=10).collect::<Vec<_>>());
}

/// Many callers with short batches: places in the table are given back and taken again while other
/// threads still look at them, and there are more batches than places.
#[test]
fn places_in_the_table_are_reused_under_load() {
    const CALLERS: usize = if cfg!(miri) { 3 } else { 80 };
    const ROUNDS: u64 = if cfg!(miri) { 10 } else { 500 };
    let x = pool();
    std::thread::scope(|s| {
        for c in 0..CALLERS as u64 {
            let x = &x;
            s.spawn(move || {
                for r in 0..ROUNDS {
                    // On this thread's stack and gone right after the call.
                    let data: Vec<u64> = (0..2 + r % 5).map(|i| c * 1_000_000 + r * 10 + i).collect();
                    let ran = AtomicUsize::new(0);
                    let tasks: Vec<_> = data
                        .iter()
                        .map(|v| {
                            let ran = &ran;
                            move || {
                                ran.fetch_add(1, Ordering::Relaxed);
                                Box::new(*v)
                            }
                        })
                        .collect();
                    if r % 2 == 0 {
                        assert_eq!(x.execute(tasks).into_iter().map(|b| *b).collect::<Vec<_>>(), data);
                    } else {
                        let mut seen = Vec::new();
                        x.execute_ordered(tasks, |b| seen.push(*b));
                        assert_eq!(seen, data);
                    }
                    assert_eq!(ran.into_inner(), data.len(), "each task runs once");
                }
            });
        }
    });
}

/// A panic is its own caller's, whoever ran the task.
#[test]
fn panics_under_load_reach_only_their_caller() {
    const CALLERS: usize = if cfg!(miri) { 2 } else { 16 };
    const ROUNDS: usize = if cfg!(miri) { 4 } else { 50 };
    let x = pool();
    std::thread::scope(|s| {
        for c in 0..CALLERS {
            let x = &x;
            s.spawn(move || {
                for _ in 0..ROUNDS {
                    let tasks: Vec<_> = (0..4).map(|i| move || if c % 2 == 0 && i == 2 { std::panic::panic_any(c) } else { i }).collect();
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| x.execute(tasks))) {
                        Ok(got) => assert_eq!((c % 2, got), (1, vec![0, 1, 2, 3])),
                        Err(p) => assert_eq!((c % 2, p.downcast_ref::<usize>()), (0, Some(&c))),
                    }
                }
            });
        }
    });
}

/// Task `i` of a pseudo-random graph waits for a few earlier or later places, by a shuffled rank.
fn waits(n: usize, i: usize, seed: usize) -> impl Iterator<Item = usize> {
    // Places reversed for odd seeds: dependencies point forward as well as backward.
    let flip = move |at: usize| if seed % 2 == 1 { n - 1 - at } else { at };
    let rank = flip(i);
    (0..rank.min(3)).map(move |k| flip((rank * 7 + k * 13 + seed * 31) % rank))
}

/// Every task sees all it waits for done, and runs once.
#[test]
fn dependencies_are_done_first() {
    let x = pool();
    let (n, seeds) = if cfg!(miri) { (12, 4) } else { (300, 200) };
    for seed in 0..seeds {
        let runs: Vec<AtomicUsize> = (0..n).map(|_| AtomicUsize::new(0)).collect();
        let mut tasks: Vec<_> = (0..n)
            .map(|i| {
                let runs = &runs;
                After::new(move || {
                    assert!(waits(n, i, seed).all(|w| runs[w].load(Ordering::Relaxed) == 1), "{i} ran too early");
                    runs[i].fetch_add(1, Ordering::Relaxed);
                    i
                })
            })
            .collect();
        for (i, t) in tasks.iter_mut().enumerate() {
            for w in waits(n, i, seed) {
                t.wait_for(w);
            }
        }
        if seed % 4 < 2 {
            assert!(x.execute(tasks).into_iter().eq(0..n));
        } else {
            let mut seen = Vec::new();
            x.execute_ordered(tasks, |o| seen.push(o));
            assert!(seen.into_iter().eq(0..n));
        }
        assert!(runs.iter().all(|r| r.load(Ordering::Relaxed) == 1));
    }
}

/// Work brought by many tasks runs once, before all of them; so does the work it brings.
#[test]
fn brought_work_runs_once_and_first() {
    let x = pool();
    let (inner, outer) = (&AtomicUsize::new(0), &AtomicUsize::new(0));
    let mut tasks: Vec<_> = (0..50).map(|_| After::new(|| outer.load(Ordering::Relaxed))).collect();
    for t in &mut tasks {
        let mut work = After::new(|| {
            assert_eq!(inner.load(Ordering::Relaxed), 1);
            outer.fetch_add(1, Ordering::Relaxed);
        });
        work.depend_on(2, || {
            inner.fetch_add(1, Ordering::Relaxed);
        });
        t.depend_on(1, work);
    }
    assert_eq!(x.execute(tasks), [1; 50]);
    assert_eq!(inner.load(Ordering::Relaxed), 1);
}

/// What waits for a task that panicked, even through others, does not run; the rest does.
#[test]
fn waiters_of_a_panic_do_not_run() {
    let x = pool();
    for ordered in [false, true] {
        let ran = AtomicUsize::new(0);
        let mut tasks: Vec<_> = (0..5usize)
            .map(|i| {
                let ran = &ran;
                After::new(move || {
                    ran.fetch_add(1 << i, Ordering::Relaxed);
                    assert!(i != 1, "one");
                })
            })
            .collect();
        tasks[1].wait_for(0);
        tasks[2].wait_for(1);
        tasks[3].wait_for(2);
        tasks[3].wait_for(4);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            if ordered { x.execute_ordered(tasks, |()| ()) } else { x.execute(tasks).clear() }
        }));
        assert_eq!(*r.unwrap_err().downcast::<&str>().unwrap(), "one");
        assert_eq!(ran.into_inner(), 0b10011);
    }
}

/// A cycle is an error, not a hang; whatever is not in it runs.
#[test]
fn a_cycle_panics() {
    let x = pool();
    for ordered in [false, true] {
        for cycle in [&[vec![1], vec![0], vec![]][..], &[vec![], vec![1], vec![]], &[vec![1], vec![2], vec![0]]] {
            let ran = AtomicUsize::new(0);
            let mut tasks: Vec<_> = cycle.iter().map(|_| After::new(|| {
                ran.fetch_add(1, Ordering::Relaxed);
            })).collect();
            for (t, waits) in tasks.iter_mut().zip(cycle) {
                for &w in waits {
                    t.wait_for(w);
                }
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if ordered { x.execute_ordered(tasks, |()| ()) } else { x.execute(tasks).clear() }
            }));
            assert!(r.unwrap_err().downcast::<String>().unwrap().contains("in a cycle"));
            assert_eq!(ran.into_inner(), cycle.iter().filter(|w| w.is_empty()).count());
        }
    }
    assert_eq!(x.execute(vec![|| 1, || 2]), [1, 2]);
}

/// Per task: the pool against one thread, for tiny tasks and for tasks of about 2 µs.
/// `cargo test --release --features std --test parallel -- --ignored --nocapture`
#[test]
#[ignore = "timing; run with --release -- --ignored --nocapture"]
#[allow(clippy::cast_precision_loss)] // ratios only
fn pool_timing() {
    const N: usize = 10_000;
    fn time(x: &impl Executor, work: u32, shape: &str) -> f64 {
        let best = (0..7).map(|_| {
            let t = std::time::Instant::now();
            for _ in 0..5 {
                let task = move || (0..work).fold(1u64, |a, i| std::hint::black_box(a ^ u64::from(i)));
                let mut tasks: Vec<_> = (0..N).map(|_| After::new(task)).collect();
                for (i, t) in tasks.iter_mut().enumerate().skip(1) {
                    match shape {
                        "chain" => t.wait_for(i - 1),
                        "tree" => t.wait_for((i - 1) / 2),
                        "layers of 100" if i >= 100 => t.wait_for(i - 100),
                        "same work" => t.depend_on(0, || ()),
                        _ => {}
                    }
                }
                std::hint::black_box(x.execute(tasks));
            }
            t.elapsed().as_nanos()
        });
        best.min().unwrap() as f64 / (5 * N) as f64
    }
    let pool = MultiThreadExecutor::default();
    println!("{} threads, ns / task", pool.threads());
    for work in [0, 2_000] {
        for shape in ["free", "same work", "tree", "layers of 100", "chain"] {
            let (one, many) = (time(&SingleThreadExecutor, work, shape), time(&pool, work, shape));
            println!("work {work:>4}  {shape:<14} one thread {one:>7.1}   pool {many:>7.1}   {:>5.1}x", one / many);
        }
    }
}
