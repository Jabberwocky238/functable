# functable

[English](README.md) · [API 文档](https://docs.rs/functable) · [性能](docs/performance.zh-CN.md)

并行跑一大批小任务，指定谁先谁后，运行时再决定调用哪个函数，全程不用 `dyn`，也没有全局变量。
线程池不加锁；除线程池外，其余功能都不需要 `std`。

许可证：[MIT](LICENSE)。

```toml
[dependencies]
functable = { version = "0.4", features = ["std"] }
```

## 跑任务

### 1. 并行跑几件不同的事，可以借用局部变量

```rust
use functable::{Executor, FixedThreadPoolExecutor};

let exec = FixedThreadPoolExecutor::default(); // 每个 CPU 一个工作线程
let (mut evens, mut total) = (Vec::<i32>::new(), 0);
let data = [1, 2, 3, 4];

exec.scope(|e| {
    e.execute(|| evens.extend(data.iter().filter(|x| *x % 2 == 0)), None);
    e.execute(|| total = data.iter().sum(), None);
}); // 到这里两个都完成了

assert_eq!(evens, [2, 4]);
assert_eq!(total, 10);
```

任何不带参数的闭包都是任务；第二个参数写它要等谁（见例 5 到 7）。任务加进去就可能开始跑。执行器建一个，到处传着用；
`SingleThreadExecutor` 的方法相同，全部在当前线程上跑。只有一个任务时可以直接 `exec.execute(task)`。

负载忽高忽低时，用能伸缩的线程池：

```rust
use functable::{Executor, FlexibleThreadPoolExecutor};

// 开始 2 个工作线程，最多 16 个；没有空闲线程、且等着跑的任务超过 8 个时，加一个
let exec = FlexibleThreadPoolExecutor::new(2..=16, 8);
exec.scope(|e| {
    for _ in 0..100 {
        e.execute(|| { /* ... */ }, None);
    }
});
assert!((2..=16).contains(&exec.current_threads()));
```

上限和下限都把调用线程算在内。超出下限的线程，闲满一秒就退出。

### 2. 收集结果

```rust
use functable::{Executor, FixedThreadPoolExecutor};

let mut squares = [0; 4];
FixedThreadPoolExecutor::default().scope(|e| {
    for (i, out) in squares.iter_mut().enumerate() {
        e.execute(move || *out = i * i, None); // 各写各的位置
    }
});
assert_eq!(squares, [0, 1, 4, 9]);
```

任务没有返回值：结果写进它借用的变量。

### 3. 在任务里再拆任务

```rust
use functable::{Executor, FixedThreadPoolExecutor};

fn sort(exec: &FixedThreadPoolExecutor, xs: &mut [u32]) {
    if xs.len() <= 1000 {
        return xs.sort_unstable(); // 够小了，再拆不划算
    }
    let mid = xs.len() / 2;
    xs.select_nth_unstable(mid); // 较小的一半放到左边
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

等待一个 scope 的线程只跑这个 scope 的任务，所以它的栈上不会堆别的东西。
要及时停止拆分：一个任务至少应有几微秒的活。

### 4. 边跑边加任务

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor, Scope};

struct Tree { children: Vec<Vec<usize>>, seen: AtomicU64 }

fn visit<'s>(e: &'s Scope<'s, '_>, tree: &'s Tree, node: usize) {
    tree.seen.fetch_or(1 << node, Ordering::Relaxed);
    for &child in &tree.children[node] {
        e.execute(move || visit(e, tree, child), None); // 可能马上在别的线程上开始
    }
}

let tree = Tree { children: vec![vec![1, 2], vec![3], vec![], vec![4], vec![]], seen: AtomicU64::new(0) };
FixedThreadPoolExecutor::default().scope(|e| visit(e, &tree, 0)); // 全部跑完才返回
assert_eq!(tree.seen.into_inner(), 0b11111);
```

任务不用等它加的任务，所以多深都不会耗尽栈。结果不需要回到拆分它的任务时，优先用这种，而不是例 3。

### 5. 一个任务等其他任务

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor};

let (rate, sum) = (AtomicU64::new(0), AtomicU64::new(0));

FixedThreadPoolExecutor::default().scope(|e| {
    let load = e.execute(|| rate.store(7, Ordering::Relaxed), None);
    let prices: Vec<u32> = [10, 20, 30]
        .map(|n| {
            let (rate, sum) = (&rate, &sum);
            // 三个都等 `load`，彼此不等
            e.execute(move || { sum.fetch_add(n * rate.load(Ordering::Relaxed), Ordering::Relaxed); }, Some(vec![load]))
        })
        .into();
    e.execute(|| assert_eq!(sum.load(Ordering::Relaxed), 420), Some(prices)); // 这个等上面三个
});
```

`execute` 返回任务号，后面的任务用它表示要等谁，等几个都行。只有已经加入的任务才有号，所以不会互相等成一圈。

### 6. 一次加很多任务

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, ExecBatch, FixedThreadPoolExecutor};

let n = AtomicU64::new(0);
let add = |by| { let n = &n; move || { n.fetch_add(by, Ordering::Relaxed); } };

FixedThreadPoolExecutor::default().scope(|e| {
    let first = e.execute(add(1), None);

    let mut batch = ExecBatch::new();
    let a = batch.add(add(10), None);
    batch.add(add(100), Some(vec![a, first])); // 等批内的一个，也等 scope 里的一个

    let ids = e.execute(batch, Some(vec![first])); // 整批再一起等它
    e.execute(|| assert_eq!(n.load(Ordering::Relaxed), 111), Some(vec![ids, ids + 1])); // 批内的任务号是连续的
});
```

往批里加任务不碰线程共享的东西，进入时一次完成。任务多、小、互不等待时划算；批内有依赖时可能反而比逐个加慢，
因为要等全部到齐才开始跑。

### 7. 不能同时跑的任务

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{Executor, FixedThreadPoolExecutor};

let balance = AtomicU64::new(0);

FixedThreadPoolExecutor::default().scope(|e| {
    let mut last: Option<u32> = None;
    for n in [1, 20, 300] {
        let balance = &balance;
        let add = move || {
            let old = balance.load(Ordering::Relaxed); // 这时没有别的任务在动它
            balance.store(old + n, Ordering::Relaxed);
        };
        last = Some(e.execute(add, last.map(|id| vec![id])));
    }
});
assert_eq!(balance.into_inner(), 321);
```

让每个任务等前一个就行。一个 scope 最多约 21 亿个任务。

## 运行时决定调用哪个函数

### 8. 按名字找函数

```rust
use functable::FnTable;

let mut ops: FnTable<&str, fn(i64, i64) -> i64> = FnTable::new();
ops.insert("add", |a, b| a + b);
ops.insert("mul", |a, b| a * b);

let mul = ops.slot("mul").unwrap(); // 名字只查一次
assert_eq!(ops[mul](6, 7), 42);     // 之后按位置直接调用
assert!(ops.get("div").is_none());
```

### 9. 一个列表里放不同的类型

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
assert_eq!(total(&mixed), 16.0);                      // 类型混在一起：运行时选函数
assert_eq!(total(&[Square(1.0), Square(2.0)]), 5.0);  // 只有一种类型：编译时就选好，直接内联
```

两次调用的是同一个 `total`。换成 `&dyn Shape`，第二次调用就享受不到内联了。

### 10. 几种类型的大量对象，并行处理

```rust
use functable::{vtable, Buckets, Executor, FixedThreadPoolExecutor};

#[vtable]
trait Body: Send + Sync {
    #[batch] // 再生成一个处理整个数组的版本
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
    for group in world.groups_mut() {           // 对象按类型分开存放
        for mut chunk in group.chunks_mut(1024) {
            e.execute(move || {
                let fns = chunk.vtable();
                (fns.step_batch)(chunk.items_mut(), 0.5); // 最多 1024 个对象只调用一次
            }, None);
        }
    }
});
assert!(world.slice::<Ball>().iter().all(|b| b.y == 97.5));
assert!(world.slice::<Cloud>().iter().all(|c| c.x == 0.5));
```

### 11. 一个小解释器

```rust
use functable::{switch, FnSet};

trait Op { fn run(stack: &mut Vec<i64>, arg: i64); }
struct Push; struct Add; struct Mul; struct Bad;
impl Op for Push { fn run(s: &mut Vec<i64>, arg: i64) { s.push(arg) } }
impl Op for Add { fn run(s: &mut Vec<i64>, _: i64) { let b = s.pop().unwrap(); *s.last_mut().unwrap() += b } }
impl Op for Mul { fn run(s: &mut Vec<i64>, _: i64) { let b = s.pop().unwrap(); *s.last_mut().unwrap() *= b } }
impl Op for Bad { fn run(_: &mut Vec<i64>, _: i64) { panic!("未知的操作码") } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Op)] // 按 trait 自动填表
struct OpFns { run: fn(&mut Vec<i64>, i64) }

let program = [(0u8, 2), (0, 3), (1, 0), (0, 4), (2, 0)]; // (2 + 3) * 4
let mut stack = Vec::new();
for (opcode, arg) in program {
    // 操作码 0 是 Push，1 是 Add，2 是 Mul，其他都是 Bad
    switch!(opcode, OpFns, [Push, Add, Mul], Bad, |op| (op.run)(&mut stack, arg));
}
assert_eq!(stack, [20]);
```

编译出来就是你手写的那个 `match`，每个分支的处理函数都内联进去。

## 性能

在 Apple M5 Max（18 线程）上：

- 3 万个约 0.45 µs 的任务：16 线程比单线程快 7.3 倍；每 100 个一层、层层等待时快 8 倍。
- 空任务单线程每个 5 ns，多线程 8 – 14 ns；闭包不超过 48 字节时不分配内存。更大的要装箱，多线程时约 100 ns。
- 要等别人的任务，每个多花 10 – 50 ns。
- 400 万个对象按类型存放：比打乱的 `Vec<enum>` 快 9 倍。

时间花在哪、全部测试数据和三个平台的对比：[docs/performance.zh-CN.md](docs/performance.zh-CN.md)。

## 不用 `std`

| 特性 | 能用什么 |
|---|---|
| `std` | 全部，包括线程池 |
| 默认（`alloc`） | 除执行器以外的全部 |
| `default-features = false` | 例 9 和例 11 用到的部分；库本身不分配内存 |
