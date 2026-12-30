# functable

[中文](README.zh-CN.md) · [API docs](https://docs.rs/functable) · [Performance](docs/performance.md)

Run many small jobs in parallel, say which must come first, and choose which function to call at
run time, all without `dyn` or global state. The thread pool takes no locks, and everything but the
pool works without `std`.

License: [MIT](LICENSE).

```toml
[dependencies]
functable = { version = "0.4", features = ["std"] }
```

## Running tasks

### 1. Run different jobs, borrowing local variables

```rust
use functable::{Executor, FixedThreadPoolExecutor};

let exec = FixedThreadPoolExecutor::default(); // one worker per CPU
let (mut evens, mut total) = (Vec::<i32>::new(), 0);
let data = [1, 2, 3, 4];

exec.scope(|e| {
    e.execute(|| evens.extend(data.iter().filter(|x| *x % 2 == 0)), None);
    e.execute(|| total = data.iter().sum(), None);
}); // both are done here

assert_eq!(evens, [2, 4]);
assert_eq!(total, 10);
```

Any closure without arguments is a task; the second argument says what it waits for (examples 5 to
7). Tasks may start at once. Create one executor and pass it around; `SingleThreadExecutor` has the
same methods and runs everything on the calling thread. For a single task there is
`exec.execute(task)`.

If the load varies, let the pool grow and shrink:

```rust
use functable::{Executor, FlexibleThreadPoolExecutor};

// 2 workers at first, 16 at most; one more whenever over 8 tasks wait and no worker is free
let exec = FlexibleThreadPoolExecutor::new(2..=16, 8);
exec.scope(|e| {
    for _ in 0..100 {
        e.execute(|| { /* ... */ }, None);
    }
});
assert!((2..=16).contains(&exec.current_threads()));
```

Both limits count the calling thread. Threads above the lower one end after a second without work.

### 2. Collect results

```rust
use functable::{Executor, FixedThreadPoolExecutor};

let mut squares = [0; 4];
FixedThreadPoolExecutor::default().scope(|e| {
    for (i, out) in squares.iter_mut().enumerate() {
        e.execute(move || *out = i * i, None); // each writes its own place
    }
});
assert_eq!(squares, [0, 1, 4, 9]);
```

Tasks return nothing: they write to what they borrow.

### 3. Split work from inside a task

```rust
use functable::{Executor, FixedThreadPoolExecutor};

fn sort(exec: &FixedThreadPoolExecutor, xs: &mut [u32]) {
    if xs.len() <= 1000 {
        return xs.sort_unstable(); // small enough: no point in splitting
    }
    let mid = xs.len() / 2;
    xs.select_nth_unstable(mid); // the lower half to the left
    let (low, high) = xs.split_at_mut(mid);
    exec.scope(|e| {
        e.execute(|| sort(exec, low), None);
        e.execute(|| sort(exec, high), None);
    });
}

let mut xs: Vec<u32> = (0..10_000).rev().collect();
sort(&FixedThreadPoolExecutor::default(), &mut xs);
assert!(xs.is_sorted());
```

A thread that waits for a scope runs tasks of that scope only, so its stack holds nothing else.
Stop splitting in time: a task should take at least a few microseconds.

### 4. Add tasks while running

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor, Scope};

struct Tree { children: Vec<Vec<usize>>, seen: AtomicU64 }

fn visit<'s>(e: &'s Scope<'s, '_>, tree: &'s Tree, node: usize) {
    tree.seen.fetch_or(1 << node, Ordering::Relaxed);
    for &child in &tree.children[node] {
        e.execute(move || visit(e, tree, child), None); // may start at once, on any thread
    }
}

let tree = Tree { children: vec![vec![1, 2], vec![3], vec![], vec![4], vec![]], seen: AtomicU64::new(0) };
FixedThreadPoolExecutor::default().scope(|e| visit(e, &tree, 0)); // returns once nothing is left
assert_eq!(tree.seen.into_inner(), 0b11111);
```

Nobody waits for the tasks they added, so it goes as deep as you like without using up the stack.
Prefer this to example 3 when the results need not come back to the task that split.

### 5. One task after others

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor};

let (rate, sum) = (AtomicU64::new(0), AtomicU64::new(0));

FixedThreadPoolExecutor::default().scope(|e| {
    let load = e.execute(|| rate.store(7, Ordering::Relaxed), None);
    let prices: Vec<u32> = [10, 20, 30]
        .map(|n| {
            let (rate, sum) = (&rate, &sum);
            // all three wait for `load`, not for each other
            e.execute(move || { sum.fetch_add(n * rate.load(Ordering::Relaxed), Ordering::Relaxed); }, Some(vec![load]))
        })
        .into();
    e.execute(|| assert_eq!(sum.load(Ordering::Relaxed), 420), Some(prices)); // and this for all three
});
```

`execute` gives the number of the task, for later ones to wait for, as many as you like. Numbers
exist only for tasks already added, so tasks cannot wait in a circle.

### 6. Many tasks at once

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, ExecBatch, FixedThreadPoolExecutor};

let n = AtomicU64::new(0);
let add = |by| { let n = &n; move || { n.fetch_add(by, Ordering::Relaxed); } };

FixedThreadPoolExecutor::default().scope(|e| {
    let first = e.execute(add(1), None);

    let mut batch = ExecBatch::new();
    let a = batch.add(add(10), None);
    batch.add(add(100), Some(vec![a, first])); // for one of the batch, and one of the scope

    let ids = e.execute(batch, Some(vec![first])); // all of the batch waits for this too
    e.execute(|| assert_eq!(n.load(Ordering::Relaxed), 111), Some(vec![ids, ids + 1])); // the numbers follow each other
});
```

A batch is filled without touching anything the threads share, and enters in one go. That pays off
for many small tasks that wait for nothing; with dependencies inside it can be slower than adding
one by one, as nothing runs before all are there.

### 7. Tasks that must not run at the same time

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor};

let balance = AtomicU64::new(0);

FixedThreadPoolExecutor::default().scope(|e| {
    let mut last: Option<u32> = None;
    for n in [1, 20, 300] {
        let balance = &balance;
        let add = move || {
            let old = balance.load(Ordering::Relaxed); // no other task touches it now
            balance.store(old + n, Ordering::Relaxed);
        };
        last = Some(e.execute(add, last.map(|id| vec![id])));
    }
});
assert_eq!(balance.into_inner(), 321);
```

Let each wait for the one before. A scope holds up to 2 billion tasks.

## Choosing the function at run time

### 8. Look a function up by name

```rust
use functable::FnTable;

let mut ops: FnTable<&str, fn(i64, i64) -> i64> = FnTable::new();
ops.insert("add", |a, b| a + b);
ops.insert("mul", |a, b| a * b);

let mul = ops.slot("mul").unwrap(); // look the name up once
assert_eq!(ops[mul](6, 7), 42);     // then call by position
assert!(ops.get("div").is_none());
```

### 9. Different types in one list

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

### 10. Many objects of a few types, in parallel

```rust
use functable::{vtable, Buckets, Executor, FixedThreadPoolExecutor};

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

FixedThreadPoolExecutor::default().scope(|e| {
    for group in world.groups_mut() {           // objects are stored by type
        for mut chunk in group.chunks_mut(1024) {
            e.execute(move || {
                let fns = chunk.vtable();
                (fns.step_batch)(chunk.items_mut(), 0.5); // one call for up to 1024 objects
            }, None);
        }
    }
});
assert!(world.slice::<Ball>().iter().all(|b| b.y == 97.5));
assert!(world.slice::<Cloud>().iter().all(|c| c.x == 0.5));
```

### 11. A small interpreter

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

- 30 000 tasks of about 0.45 µs: 7.3× faster on 16 threads than on one; 8× in layers of 100 that
  wait for each other.
- An empty task costs 5 ns on one thread, 8 – 14 ns on many, and no allocation if its closure has at
  most 48 bytes. Larger ones are boxed, about 100 ns on many threads.
- A task that waits for another costs 10 – 50 ns more.
- Four million objects stored by type: 9× faster than a shuffled `Vec<enum>`.

Where the time goes, all benchmarks and three platforms: [docs/performance.md](docs/performance.md).

## Without `std`

| features | what you get |
|---|---|
| `std` | everything, with the thread pool |
| default (`alloc`) | everything except the executors |
| `default-features = false` | what examples 9 and 11 use; the crate allocates nothing |
