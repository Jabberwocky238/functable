# functable

[English](README.md) · [API 文档](https://docs.rs/functable) · [性能](docs/performance.zh-CN.md)

并行跑一大批小任务，指定谁先谁后，运行时再决定调用哪个函数，全程不用 `dyn`，也没有全局变量。
线程池不加锁；除线程池外，其余功能都不需要 `std`。

许可证：[MIT](LICENSE)。

```toml
[dependencies]
functable = { version = "0.3", features = ["std"] }
```

## 跑任务

### 1. 跑一批任务

```rust
use functable::{Executor, MultiThreadExecutor};

let exec = MultiThreadExecutor::default(); // 每个 CPU 一个线程
let squares = exec.execute((0..4).map(|i| move || i * i).collect());
assert_eq!(squares, [0, 1, 4, 9]); // 按任务放进去的顺序返回
```

闭包和无参函数都能直接当任务。执行器建一个就够，到处传引用。`SingleThreadExecutor` 的用法完全一样，
只是全在当前线程上跑。

### 2. 几件不同的事，直接借用局部变量

```rust
use functable::{Executor, MultiThreadExecutor};

let exec = MultiThreadExecutor::default();
let (mut evens, mut total) = (Vec::<i32>::new(), 0);
let data = [1, 2, 3, 4];

exec.split(|s| {
    s.spawn(|| evens.extend(data.iter().filter(|x| *x % 2 == 0)));
    s.spawn(|| total = data.iter().sum());
}); // 走到这里，两件都做完了

assert_eq!(evens, [2, 4]);
assert_eq!(total, 10);
```

`spawn` 只是登记任务，闭包返回后整批才开始跑，所以可以放在循环和条件里。

### 3. 在任务里继续拆任务

```rust
use functable::{Executor, MultiThreadExecutor};

fn sort(exec: &MultiThreadExecutor, xs: &mut [u32]) {
    if xs.len() <= 1000 {
        return xs.sort_unstable(); // 够小了，不值得再拆
    }
    let mid = xs.len() / 2;
    xs.select_nth_unstable(mid); // 小的一半放到左边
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

等子任务的线程会顺手去做别的任务，所以怎么嵌套都不会占着线程空等。但要适时停止拆分：一个任务至少要有
几微秒的活。

### 4. 一个做完再做另一个

```rust
use std::sync::Mutex;
use functable::{After, Executor, MultiThreadExecutor};

let log = Mutex::new(Vec::new());
let step = |name| After::new({ let log = &log; move || log.lock().unwrap().push(name) });

let mut tasks = vec![step("上菜"), step("做菜"), step("买菜")];
tasks[0].wait_for(1); // 上菜要等做菜（下标 1）
tasks[1].wait_for(2); // 做菜要等买菜（下标 2）

MultiThreadExecutor::default().execute(tasks);
assert_eq!(*log.lock().unwrap(), ["买菜", "做菜", "上菜"]);
```

互不等待的任务照样并行。互相等成一圈会直接 panic，不会卡死。

### 5. 几个任务需要同一项准备工作

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{After, Executor, MultiThreadExecutor};

let rate = AtomicU64::new(0);
const LOAD_RATE: u64 = 1; // 给这件工作起的编号，随便取

let mut prices: Vec<_> = [10, 20, 30]
    .map(|amount| After::new({ let rate = &rate; move || amount * rate.load(Ordering::Acquire) }))
    .into();
for p in &mut prices {
    p.depend_on(LOAD_RATE, || rate.store(7, Ordering::Release)); // 三个任务都要，只做一次
}
assert_eq!(MultiThreadExecutor::default().execute(prices), [70, 140, 210]);
```

准备工作自己也可以有依赖，传另一个 `After` 就行。想按自己的数据算出依赖，或者跳过已经做完的工作，就给自己的类型实现
[`Execute`](https://docs.rs/functable/latest/functable/trait.Execute.html)。

## 运行时决定调用哪个函数

### 6. 按名字找函数

```rust
use functable::FnTable;

let mut ops: FnTable<&str, fn(i64, i64) -> i64> = FnTable::new();
ops.insert("add", |a, b| a + b);
ops.insert("mul", |a, b| a * b);

let mul = ops.slot("mul").unwrap(); // 名字只查一次
assert_eq!(ops[mul](6, 7), 42);     // 之后按位置直接调用
assert!(ops.get("div").is_none());
```

### 7. 一个列表里放不同的类型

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

### 8. 几种类型的大量对象，并行处理

```rust
use functable::{vtable, Buckets, Executor, MultiThreadExecutor};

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

MultiThreadExecutor::default().split(|s| {
    for group in world.groups_mut() {           // 对象按类型分开存放
        for mut chunk in group.chunks_mut(1024) {
            s.spawn(move || {
                let fns = chunk.vtable();
                (fns.step_batch)(chunk.items_mut(), 0.5); // 最多 1024 个对象只调用一次
            });
        }
    }
});
assert!(world.slice::<Ball>().iter().all(|b| b.y == 97.5));
assert!(world.slice::<Cloud>().iter().all(|c| c.x == 0.5));
```

### 9. 一个小解释器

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

- 1 万个约 0.5 µs 的任务：线程池比单线程快 3.5 倍；每 100 个一层、层层等待时快 6.6 倍。
- 空任务用线程池**反而更慢**（每个约 160 ns，单线程只要 6 ns）：把任务做大一点。
- 加依赖，每个任务多花 10 – 35 ns。
- 400 万个对象按类型存放：比打乱的 `Vec<enum>` 快 9 倍。

时间花在哪、全部测试数据和三个平台的对比：[docs/performance.zh-CN.md](docs/performance.zh-CN.md)。

## 不用 `std`

| 特性 | 能用什么 |
|---|---|
| `std` | 全部，包括线程池 |
| 默认（`alloc`） | 除 `MultiThreadExecutor` 以外的全部 |
| `default-features = false` | 例 7 和例 9 用到的部分；库本身不分配内存 |
