//! `Execute::depend` / `finished` and `After`, as `SingleThreadExecutor` honours them.

use std::sync::Mutex;

use functable::{After, BoxExecute, Dependency, Execute, Executor, SingleThreadExecutor};

type Log = Mutex<Vec<u64>>;

/// Logs `id` when it runs.
fn logs(log: &Log, id: u64) -> impl Execute<'_, Output = ()> {
    move || log.lock().unwrap().push(id)
}

/// Logs `id` when it runs, after the tasks at `waits`.
fn logs_after<'t>(log: &'t Log, id: u64, waits: &[usize]) -> After<'t, impl Execute<'t, Output = ()>> {
    let mut t = After::new(logs(log, id));
    for &w in waits {
        t.wait_for(w);
    }
    t
}

fn outputs<'t, E: Execute<'t>>(tasks: Vec<E>) -> Vec<E::Output> {
    SingleThreadExecutor.execute(tasks)
}

/// Work 0, done already if `.1`; brings work 9 of its own.
struct Zero<'t>(&'t Log, bool, bool);

impl<'t> Execute<'t> for Zero<'t> {
    type Output = ();

    fn execute(self) {
        self.0.lock().unwrap().push(0);
    }

    fn depend(&mut self) -> Option<Dependency<'t>> {
        let first = !std::mem::replace(&mut self.2, true);
        first.then(|| Dependency::Work(9, BoxExecute::new(logs(self.0, 9))))
    }

    fn finished(&self) -> bool {
        self.1
    }
}

/// Two tasks bring the same dependency: it runs once, after its own dependency, before both.
/// Finished already, neither it nor its own dependency runs.
#[test]
fn brought_dependencies_run_first_and_once_unless_finished() {
    for (finished, want) in [(false, vec![9, 0, 1, 2]), (true, vec![1, 2])] {
        let log = Log::default();
        let mut tasks = vec![logs_after(&log, 1, &[]), logs_after(&log, 2, &[])];
        for t in &mut tasks {
            t.depend_on(0, Zero(&log, finished, false));
        }
        outputs(tasks);
        assert_eq!(*log.lock().unwrap(), want);
    }
}

/// Many keys, each brought twice, of patterns a weak hash would pile up.
#[test]
fn each_key_runs_once() {
    const N: u64 = if cfg!(miri) { 40 } else { 5_000 };
    for spread in [|i| i, |i| i << 32, |i: u64| i.rotate_right(8), |i| u64::MAX - i * 1024] {
        let log = Log::default();
        let mut tasks: Vec<_> = (0..2 * N).map(|_| After::new(|| ())).collect();
        for (i, t) in (0..).zip(&mut tasks) {
            t.depend_on(spread(i % N), logs(&log, i % N));
        }
        outputs(tasks);
        let mut ran = log.into_inner().unwrap();
        ran.sort_unstable();
        assert!(ran.into_iter().eq(0..N));
    }
}

#[test]
fn waits_for_tasks_of_the_batch() {
    let log = Log::default();
    outputs(vec![logs_after(&log, 0, &[2]), logs_after(&log, 1, &[]), logs_after(&log, 2, &[1])]);
    assert_eq!(*log.lock().unwrap(), [1, 2, 0]);
}

/// 0 <- 1, 2 <- 3: 3 waits for both, and runs once.
#[test]
fn a_diamond_is_no_cycle() {
    let log = Log::default();
    outputs(vec![logs_after(&log, 0, &[]), logs_after(&log, 1, &[0]), logs_after(&log, 2, &[0]), logs_after(&log, 3, &[1, 2])]);
    assert_eq!(*log.lock().unwrap(), [0, 1, 2, 3]);
}

#[test]
fn outputs_stay_in_task_order() {
    let mut tasks: Vec<_> = (0..3u64).map(|i| After::new(move || i * 10)).collect();
    tasks[0].wait_for(2);
    assert_eq!(outputs(tasks), [0, 10, 20]);
}

/// Added dependencies come first, in the order added, then the wrapped task's own.
#[test]
fn after_wraps_any_task() {
    let log = Log::default();
    let mut task = After::new(Zero(&log, true, false));
    task.depend_on(20, || ());
    task.wait_for(10);
    let next = std::iter::from_fn(|| task.depend());
    let deps: Vec<_> = next.map(|d| match d { Dependency::Task(at) => (at as u64, false), Dependency::Work(key, _) => (key, true) }).collect();
    assert_eq!(deps, [(20, true), (10, false), (9, true)]);
    assert!(task.finished());
    assert!(log.lock().unwrap().is_empty(), "handing out runs nothing");
}

#[test]
fn closures_have_no_dependencies() {
    let mut task = || 5;
    assert!(Execute::depend(&mut task).is_none() && !Execute::finished(&task));
}

/// Found before anything runs.
#[test]
fn waiting_for_a_place_the_batch_lacks_panics() {
    let log = Log::default();
    let tasks = vec![logs_after(&log, 0, &[]), logs_after(&log, 1, &[2])];
    let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| outputs(tasks))).unwrap_err();
    assert_eq!(panic.downcast_ref::<String>().unwrap(), "no task 2 in a batch of 2");
    assert!(log.lock().unwrap().is_empty());
}

/// Whatever is not in the cycle, nor waits for it, still runs.
#[test]
fn a_cycle_panics() {
    for cycle in [&[vec![1], vec![0], vec![]][..], &[vec![0], vec![0], vec![]]] {
        let log = Log::default();
        let tasks = (0..).zip(cycle).map(|(i, waits)| logs_after(&log, i, waits)).collect();
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| outputs(tasks))).unwrap_err();
        assert!(panic.downcast_ref::<String>().unwrap().contains("in a cycle"));
        assert_eq!(*log.lock().unwrap(), [2]);
    }
}

/// `n` tasks that each write a slot: what the batch costs per task, building it included.
/// `cargo test --release --test depend -- --ignored --nocapture`
#[test]
#[ignore = "timing; run with --release -- --ignored --nocapture"]
#[allow(clippy::cast_precision_loss)] // ratios only
fn dependency_timing() {
    use std::hint::black_box;

    fn time(name: &str, n: usize, mut batch: impl FnMut(&mut [u64])) {
        let mut out = vec![0u64; n];
        let reps = (400_000 / n).max(3);
        let best = (0..9).map(|_| {
            let t = std::time::Instant::now();
            (0..reps).for_each(|_| batch(black_box(&mut out)));
            t.elapsed().as_nanos()
        });
        println!("n = {n:>6}  {name:<34} {:>7.2} ns / task", best.min().unwrap() as f64 / (n * reps) as f64);
    }
    fn tasks(out: &mut [u64]) -> Vec<After<'_, impl Execute<'_, Output = ()>>> {
        (0..)
            .zip(out)
            .map(|(i, o)| {
                After::new(move || *o = black_box(i))
            })
            .collect()
    }

    for n in [8, 64, 1_000, 100_000] {
        time("plain loop, closures", n, |out| {
            let tasks: Vec<_> = (0..).zip(out).map(|(i, o)| move || *o = black_box(i)).collect();
            tasks.into_iter().for_each(Execute::execute);
        });
        time("executor, closures", n, |out| {
            SingleThreadExecutor.execute_ordered((0..).zip(out).map(|(i, o)| move || *o = black_box(i)).collect(), |()| ());
        });
        time("After, no dependency", n, |out| SingleThreadExecutor.execute_ordered(tasks(out), |()| ()));
        time("each waits for the one before", n, |out| {
            let mut ts = tasks(out);
            (1..).zip(&mut ts[1..]).for_each(|(i, t)| t.wait_for(i - 1));
            SingleThreadExecutor.execute_ordered(ts, |()| ());
        });
        time("each waits for the one after", n, |out| {
            let mut ts = tasks(out);
            (1..).zip(&mut ts[..n - 1]).for_each(|(i, t)| t.wait_for(i));
            SingleThreadExecutor.execute_ordered(ts, |()| ());
        });
        time("each brings the same dependency", n, |out| {
            let mut ts = tasks(out);
            for t in &mut ts {
                t.depend_on(0, || ());
            }
            SingleThreadExecutor.execute_ordered(ts, |()| ());
        });
        time("each brings its own dependency", n, |out| {
            let mut ts = tasks(out);
            (0..).zip(&mut ts).for_each(|(i, t)| t.depend_on(i, || ()));
            SingleThreadExecutor.execute_ordered(ts, |()| ());
        });
    }
}

/// Task 0 waits for 1, 1 for 2, ...: no recursion to overflow the stack.
#[test]
fn long_backward_chain() {
    const N: usize = if cfg!(miri) { 100 } else { 100_000 };
    let mut tasks: Vec<_> = (0..N).map(|i| After::new(move || i)).collect();
    (1..).zip(&mut tasks[..N - 1]).for_each(|(i, t)| t.wait_for(i));
    assert!(outputs(tasks).into_iter().eq(0..N));
}
