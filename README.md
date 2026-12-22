# functable

[中文](README.zh-CN.md) · [API docs](https://docs.rs/functable) · [Performance](docs/performance.md)

Run many small jobs in parallel, say which must come first, and choose which function to call at
run time, all without `dyn` or global state. The thread pool takes no locks, and everything but the
pool works without `std`.

License: [MIT](LICENSE).

```toml
[dependencies]
functable = { version = "0.3", features = ["std"] }
```

## Running tasks

### 1. Run a batch

```rust
use functable::{Executor, MultiThreadExecutor};

let exec = MultiThreadExecutor::default(); // one worker per CPU
let squares = exec.execute((0..4).map(|i| move || i * i).collect());
assert_eq!(squares, [0, 1, 4, 9]); // in the order the tasks went in
```

Any closure or function without arguments is a task. Create one executor and pass it around;
`SingleThreadExecutor` has the same methods and runs everything on the calling thread.

### 2. Different jobs, borrowing local variables

```rust
use functable::{Executor, MultiThreadExecutor};

let exec = MultiThreadExecutor::default();
let (mut evens, mut total) = (Vec::<i32>::new(), 0);
let data = [1, 2, 3, 4];

exec.split(|s| {
    s.spawn(|| evens.extend(data.iter().filter(|x| *x % 2 == 0)));
    s.spawn(|| total = data.iter().sum());
}); // both are done here

assert_eq!(evens, [2, 4]);
assert_eq!(total, 10);
```

`spawn` only records a task; the batch starts when the closure returns, so call it in loops and
branches as you like.

### 3. Split work from inside a task

```rust
use functable::{Executor, MultiThreadExecutor};

fn sort(exec: &MultiThreadExecutor, xs: &mut [u32]) {
    if xs.len() <= 1000 {
        return xs.sort_unstable(); // small enough: no point in splitting
    }
    let mid = xs.len() / 2;
    xs.select_nth_unstable(mid); // the lower half to the left
    let (low, high) = xs.split_at_mut(mid);
    exec.split(|s| {
        s.spawn(|| sort(exec, low));
        s.spawn(|| sort(exec, high));
    });
}

let mut xs: Vec<u32> = (0..10_000).rev().collect();
sort(&MultiThreadExecutor::default(), &mut xs);
assert!(xs.is_sorted());
```

A thread that waits for its subtasks runs other tasks meanwhile, so nesting never blocks a worker.
Stop splitting in time: a task should take at least a few microseconds.

### 4. One task after another

```rust
use std::sync::Mutex;
use functable::{After, Executor, MultiThreadExecutor};

let log = Mutex::new(Vec::new());
let step = |name| After::new({ let log = &log; move || log.lock().unwrap().push(name) });

let mut tasks = vec![step("serve"), step("cook"), step("shop")];
tasks[0].wait_for(1); // serve after cook (task 1)
tasks[1].wait_for(2); // cook after shop (task 2)

MultiThreadExecutor::default().execute(tasks);
assert_eq!(*log.lock().unwrap(), ["shop", "cook", "serve"]);
```

Tasks that do not wait for each other still run in parallel. Tasks that wait in a circle are an
error (a panic), not a hang.

### 5. Several tasks need the same preparation

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{After, Executor, MultiThreadExecutor};

let rate = AtomicU64::new(0);
const LOAD_RATE: u64 = 1; // names the work; any number you like

let mut prices: Vec<_> = [10, 20, 30]
    .map(|amount| After::new({ let rate = &rate; move || amount * rate.load(Ordering::Acquire) }))
    .into();
for p in &mut prices {
    p.depend_on(LOAD_RATE, || rate.store(7, Ordering::Release)); // three tasks ask, it runs once
}
assert_eq!(MultiThreadExecutor::default().execute(prices), [70, 140, 210]);
```

The preparation can have dependencies too: pass another `After`. To work dependencies out from
your own data, or skip work already done, implement
[`Execute`](https://docs.rs/functable/latest/functable/trait.Execute.html) for your own type.

## Choosing the function at run time

### 6. Look a function up by name

```rust
use functable::FnTable;

let mut ops: FnTable<&str, fn(i64, i64) -> i64> = FnTable::new();
ops.insert("add", |a, b| a + b);
ops.insert("mul", |a, b| a * b);

let mul = ops.slot("mul").unwrap(); // look the name up once
assert_eq!(ops[mul](6, 7), 42);     // then call by position
assert!(ops.get("div").is_none());
```

### 7. Different types in one list

```rust
use functable::{vtable, Obj};

#[vtable]
trait Shape { fn area(&self) -> f64; }

struct Square(f64);
struct Rect(f64, f64);
impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
impl Shape for Rect { fn area(&self) -> f64 { self.0 * self.1 } }

fn total<S: Shape>(shapes: &[S]) -> f64 { shapes.iter().map(Shape::area).sum() }

let (a, b) = (Square(2.0), Rect(3.0, 4.0));
let mixed: [Obj<'_, ShapeVtable>; 2] = [Obj::new(&a), Obj::new(&b)];
assert_eq!(total(&mixed), 16.0);                      // mixed types: chosen at run time
assert_eq!(total(&[Square(1.0), Square(2.0)]), 5.0);  // one type: chosen at compile time, inlined
```

The same `total` serves both. With `&[&dyn Shape]` the second call would lose the inlining too.

### 8. Many objects of a few types, in parallel

```rust
use functable::{vtable, Buckets, Executor, MultiThreadExecutor};

#[vtable]
trait Body: Send + Sync {
    #[batch] // also generate a version for a whole array
    fn step(&mut self, dt: f64);
}
struct Ball { y: f64, v: f64 }
struct Cloud { x: f64 }
impl Body for Ball { fn step(&mut self, dt: f64) { self.v -= 10.0 * dt; self.y += self.v * dt; } }
impl Body for Cloud { fn step(&mut self, dt: f64) { self.x += dt; } }

let mut world: Buckets<BodyVtable> = Buckets::new();
world.extend((0..5000).map(|_| Ball { y: 100.0, v: 0.0 }));
world.extend((0..5000).map(|_| Cloud { x: 0.0 }));

MultiThreadExecutor::default().split(|s| {
    for group in world.groups_mut() {           // objects are stored by type
        for mut chunk in group.chunks_mut(1024) {
            s.spawn(move || {
                let fns = chunk.vtable();
                (fns.step_batch)(chunk.items_mut(), 0.5); // one call for up to 1024 objects
            });
        }
    }
});
assert!(world.slice::<Ball>().iter().all(|b| b.y == 97.5));
assert!(world.slice::<Cloud>().iter().all(|c| c.x == 0.5));
```

### 9. A small interpreter

```rust
use functable::{switch, FnSet};

trait Op { fn run(stack: &mut Vec<i64>, arg: i64); }
struct Push; struct Add; struct Mul; struct Bad;
impl Op for Push { fn run(s: &mut Vec<i64>, arg: i64) { s.push(arg) } }
impl Op for Add { fn run(s: &mut Vec<i64>, _: i64) { let b = s.pop().unwrap(); *s.last_mut().unwrap() += b } }
impl Op for Mul { fn run(s: &mut Vec<i64>, _: i64) { let b = s.pop().unwrap(); *s.last_mut().unwrap() *= b } }
impl Op for Bad { fn run(_: &mut Vec<i64>, _: i64) { panic!("unknown opcode") } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Op)] // fill the table from the trait
struct OpFns { run: fn(&mut Vec<i64>, i64) }

let program = [(0u8, 2), (0, 3), (1, 0), (0, 4), (2, 0)]; // (2 + 3) * 4
let mut stack = Vec::new();
for (opcode, arg) in program {
    // opcode 0 is Push, 1 is Add, 2 is Mul, anything else Bad
    switch!(opcode, OpFns, [Push, Add, Mul], Bad, |op| (op.run)(&mut stack, arg));
}
assert_eq!(stack, [20]);
```

This compiles to the `match` you would write by hand, with the handlers inlined.

## Performance

On an Apple M5 Max (18 threads):

- 10 000 tasks of about 0.5 µs: 3.5× faster on the pool than on one thread; 6.6× in layers of 100
  that wait for each other.
- Empty tasks are **slower** on the pool (about 160 ns each against 6): make tasks bigger.
- Dependencies cost 10 – 35 ns per task.
- Four million objects stored by type: 9× faster than a shuffled `Vec<enum>`.

Where the time goes, all benchmarks and three platforms: [docs/performance.md](docs/performance.md).

## Without `std`

| features | what you get |
|---|---|
| `std` | everything, with the thread pool |
| default (`alloc`) | everything except `MultiThreadExecutor` |
| `default-features = false` | what examples 7 and 9 use; the crate allocates nothing |
