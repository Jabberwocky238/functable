# functable

[English](README.md)

在 Rust 里手写函数指针表：虚函数表、跳转表、按键注册表。`no_std`，不用 `dyn`，不用 `static` 全局变量。

| 组件 | 作用 |
|---|---|
| `#[vtable]` | 挂在 trait 上：生成虚表、让句柄实现该 trait、生成批量调用；泛型代码同时接收具体类型和句柄 |
| `FnSet` | 虚表：字段全是 `fn` 指针的 `Copy` 结构体 |
| `#[derive(FnSet)]` | 生成 `FnSet` 和泛型 `FnSetOf<T>` 实现，不用写 `unsafe` |
| `FnSetOf<T>` | 给类型 `T` 填表；`const VTABLE: &'static Self` 是编译期常量，同一个 `T` 全程序只有一份 |
| `This` / `ThisMut` | 虚函数收到的擦除后的接收者，`unsafe cast::<T>()` 还原 |
| `Obj` / `ObjMut` | 胖指针 `(数据, &虚表)`：手写的 `&dyn`；`type_key` 用于按类型排序 / 分组 |
| `Virtual` / `Thin` / `ThinMut` | C++ vptr 布局：虚表指针存在对象前面，句柄只有一个字长 |
| `switch!` | 按位置分派一个封闭的类型集合：展开成字面的 `match`，处理函数内联 |
| `TypeList` / `TypeRow` / `types!` | 编译期类型列表；位置即编号，`ROW` 是编译期算好的虚表数组 |
| `JumpTable<V, N>` | 稠密 `[V; N]`，可在 `const` 里构造；`N = 256` 时 `byte(u8)` 无边界检查 |
| `Buckets<V>`（`alloc`） | 按类型存放的值：按类型取切片给泛型代码，批量调用时每种类型一次间接调用 |
| `Threads<SEND, SYNC>` | 表接纳哪些类型，从而决定哪些句柄能跨线程 |
| `Execute` / `Executor` / `Split`（`alloc`） | 执行器要实现的接口；`Split` 把任务存在竞技场里，不用 `Box<dyn>` |
| `FnTable<K, V>` / `Slot`（`alloc`） | 运行期注册表（插件、文件里读到的名字），槽位稳定，热路径按槽位直取 |

## `#[vtable]`：一个 trait，静态和动态分派都能用

在 trait 上加 `#[vtable]`，**泛型代码就能同时接收**具体类型（单态化、内联）和句柄（经手写虚表动态分派）。
业务逻辑写一次 `fn f<S: Shape>`：类型已知的地方走快路径，只有类型确实要到运行时才知道时才付函数指针的代价。

```rust
use functable::{vtable, Buckets, Obj};

#[vtable]
trait Shape {
    fn area(&self) -> f64;
    #[batch]
    fn scaled(&self, k: f64) -> f64;
}
struct Square(f64);
struct Circle(f64);
impl Shape for Square {
    fn area(&self) -> f64 { self.0 * self.0 }
    fn scaled(&self, k: f64) -> f64 { self.area() * k }
}
impl Shape for Circle {
    fn area(&self) -> f64 { 3.0 * self.0 * self.0 }
    fn scaled(&self, k: f64) -> f64 { self.area() * k }
}

fn total<S: Shape>(xs: &[S]) -> f64 { xs.iter().map(Shape::area).sum() }

let squares = [Square(1.0), Square(2.0)];
assert_eq!(total(&squares), 5.0);                  // 静态：单态化

let c = Circle(1.0);
let mixed: [Obj<'_, ShapeVtable>; 2] = [Obj::new(&squares[0]), Obj::new(&c)];
assert_eq!(total(&mixed), 4.0);                    // 动态：同一个函数

// 批量：按类型存放，每种类型一次间接调用，内部是单态循环
let mut b: Buckets<ShapeVtable> = Buckets::new();
b.extend([Square(1.0), Square(2.0)]); b.extend([Circle(1.0)]); // one group lookup per batch
let mut out = Vec::new();
ShapeBatch::scaled(&b, 10.0, |xs| out.extend_from_slice(xs)); // `ShapeBatch` 由宏生成
assert_eq!(out, [10.0, 40.0, 30.0]);               // 分桶顺序：先方形，后圆形
assert_eq!(total(b.slice::<Square>()), 5.0);       // 按类型取切片：单态化
```

对 `trait Shape` 生成的内容：

| 生成项 | 说明 |
|---|---|
| `ShapeVtable` | 虚表：每个方法一个字段（接收者为 `This` / `ThisMut`），每个 `#[batch]` 方法再加一个 `<m>_batch` |
| `impl FnSetOf<T: Shape>` | 填表；有方法返回借用 `self` 的值时追加 `T: 'static` |
| `impl Shape for ObjMut / ThinMut` | 总是生成 |
| `impl Shape for Obj / Thin` | 仅当所有方法都是 `&self`（它们只借出 `&T`） |
| `trait ShapeBatch` 及其对 `Buckets<ShapeVtable>` 的实现 | 有 `#[batch]` 方法时生成；`&self` 方法把结果按块（栈上缓冲区）交给一个闭包，`&mut self` 方法原地执行；参数会传给每个值，所以必须是 `Copy` |
| `type Threads` | 由父 trait 决定，见[多线程](#多线程) |

规则与 `dyn` 相同：不带 `self` 的方法、泛型方法、签名里用到 `Self` 的方法进不了虚表，给它加 `where Self: Sized`
和默认实现即可（句柄使用默认实现）。关联常量需要默认值。表的条目若不是"一个方法一项"（如跳转表里不带接收者的函数、
来自多个 trait 的条目），用 `#[derive(FnSet)]`。

## 多线程

擦除类型的同时，编译器也就不知道它是否 `Send` / `Sync` 了，所以每张表都要声明自己接纳什么样的类型：
`type Threads = Threads<SEND, SYNC>`。句柄只接受满足条件的类型（在值进入句柄时检查：`Obj::new`、`Buckets::extend` 等），
相应地，它们可以像所代表的引用一样跨线程：

| 句柄 | 何时 `Send` | 何时 `Sync` |
|---|---|---|
| `Obj`、`Thin`、`Bucket`（相当于 `&T`） | `SYNC` | `SYNC` |
| `ObjMut`、`ThinMut`、`BucketMut`（相当于 `&mut T`） | `SEND` | `SYNC` |
| `Buckets`（持有 `T`） | `SEND` | `SYNC` |

`#[vtable]` 从父 trait 读取约束（`trait Job: Send + Sync`），`#[derive(FnSet)]` 从约束里读取（`#[fnset(Job + Send + Sync)]`）；
都没写时为 `Local`：接纳所有类型，句柄不能离开所在线程。虚表本身是不可变常量，不需要任何锁。

并行批量处理：把一种类型的值切成几段，每段交给一个作用域线程。

```rust
use functable::{vtable, Buckets};

#[vtable]
trait Job: Send + Sync {
    #[batch]
    fn run(&mut self, step: u64);
}
struct Counter(u64);
impl Job for Counter { fn run(&mut self, step: u64) { self.0 += step; } }

let mut b: Buckets<JobVtable> = Buckets::new();
b.extend((0..1000).map(Counter));
std::thread::scope(|s| {
    for g in b.groups_mut() {
        for mut chunk in g.chunks_mut(256) {
            s.spawn(move || {
                let v = chunk.vtable();
                (v.run_batch)(chunk.items_mut(), 1);
            });
        }
    }
});
assert_eq!(b.slice::<Counter>().iter().map(|c| c.0).sum::<u64>(), 499_500 + 1000);
```

## 执行器

`Execute`（一个任务）、`Executor`（执行一批任务，输出按任务顺序返回，`execute_ordered` 边完成边交付）和 `Split`
（作用域式 `spawn`）是接口，实现有两个：`SingleThreadExecutor`（全在
调用线程上，`alloc`）和 `MultiThreadExecutor`（无锁线程池，`std`）。
`Split` 存任务不用 `Box<dyn FnOnce>`：所有闭包依次写进同一块竞技场内存，每个配一个单态化的函数指针来执行（对齐超过
16 字节的闭包改为装箱）。

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{After, Executor, SingleThreadExecutor, Split};

let exec = SingleThreadExecutor; // 或 MultiThreadExecutor::default()，需要 `std` 特性

// 一批任务：输出按任务顺序返回
let squares = exec.execute((0..4u64).map(|i| move || i * i).collect());
assert_eq!(squares, [0, 1, 4, 9]);

// 在任务内部使用：把执行器的引用传进去，任务里照样 split / execute
fn fill(exec: &(impl Executor + Sync), out: &mut [u64]) {
    if out.len() <= 2 {
        return out.fill(1);
    }
    let (a, b) = out.split_at_mut(out.len() / 2);
    exec.split(|s: &mut Split<'_>| {
        s.spawn(move || fill(exec, a)); // 子任务，可以继续往下拆
        s.spawn(move || fill(exec, b));
    });
}
let mut out = [0; 16];
fill(&exec, &mut out);
assert_eq!(out, [1; 16]);

// 追加任务：spawn 可以放在循环和条件里，split 的闭包结束后一起交给执行器
let mut parts = [0u64; 4];
exec.split(|s| {
    for (i, p) in parts.iter_mut().enumerate() {
        if i != 2 {
            s.spawn(move || *p = i as u64 * 10);
        }
    }
});
assert_eq!(parts, [0, 10, 0, 30]);

// 带依赖的任务：After 包住任意任务，execute 和 depend 都不用自己写
let (rate, loads) = (&AtomicU64::new(0), &AtomicU64::new(0));
const RATE: u64 = 1; // key 代表“加载 rate”这件工作
let mut tasks: Vec<_> = (1..=3u64).map(|n| After::new(move || n * rate.load(Ordering::Acquire))).collect();
for t in &mut tasks {
    // 补充依赖：交给执行器之前随时可以加
    t.depend_on(RATE, move || {
        rate.store(7, Ordering::Release);
        loads.fetch_add(1, Ordering::Relaxed);
    });
}
assert_eq!(exec.execute(tasks), [7, 14, 21]);
assert_eq!(loads.load(Ordering::Relaxed), 1); // 三个任务都需要它，只加载一次

// 等同一批里的另一个任务：写它在批里的下标；输出仍按任务顺序返回
let total = &AtomicU64::new(0);
let mut tasks: Vec<_> = (0..3u64)
    .map(|i| After::new(move || total.fetch_add(i + 1, Ordering::AcqRel)))
    .collect();
tasks[0].wait_for(1);
tasks[0].wait_for(2);
assert_eq!(exec.execute(tasks), [5, 0, 2]);
```

闭包的前 512 字节放在栈上，条目表就是交给执行器的那个 `Vec`，所以一次普通的 split 只分配一次内存：8 个任务的 split
每个任务约 3.6 ns，大的 split 约 2.3 ns；每任务一个 `Box<dyn FnOnce>` 则要 11 – 14 ns（见性能测试）。

规则：
- 执行器只在入口处建一个，按引用一路传下去。任务里调 `execute` / `split`，返回时子任务都已完成。
- 已经交出去的批次不能再加任务；任务开始执行后也不能再补依赖。这时发现的活，在任务里再 `split` 一次。
- `depend_on(key, work)` 附上做这件工作的任务，相同的 key 只执行一次；依赖没有输出，结果写到双方都能看到的地方。
- `wait_for(下标)` 等同一批里的任务。下标越界或成环都会 panic。
- 要边查边给依赖，或要跳过已经做完的工作（`finished`），自己实现 `Execute`。
- 依赖由执行器处理，不调用 `depend` 的会忽略依赖；`run_in_order` 是单线程的现成实现。

以下各节是 `#[vtable]` 底下的各层。

## 虚表与胖指针

```rust
use functable::{FnSet, Obj, This};

trait Shape { fn area(&self) -> f64; }
struct Square(f64);
struct Circle(f64);
impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
impl Shape for Circle { fn area(&self) -> f64 { 3.0 * self.0 * self.0 } }

/// 虚表：每个函数一个字段；派生宏给所有 Shape 填好
#[derive(Clone, Copy, FnSet)]
#[fnset(Shape)]
struct ShapeFns { area: fn(This<'_>) -> f64 }

let (sq, ci) = (Square(2.0), Circle(1.0));
let shapes: [Obj<'_, ShapeFns>; 2] = [Obj::new(&sq), Obj::new(&ci)];
let total: f64 = shapes.iter().map(|o| { let (v, this) = o.parts(); (v.area)(this) }).sum();
assert_eq!(total, 7.0);
```

## 单字长句柄（vptr 放在值前面）

```rust
use functable::{FnSet, Thin, This, Virtual};

trait Named { fn name(&self) -> &'static str; }
struct Dog;
struct Cat(u8);
impl Named for Dog { fn name(&self) -> &'static str { "dog" } }
impl Named for Cat { fn name(&self) -> &'static str { "cat" } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Named)]
struct NamedFns { name: fn(This<'_>) -> &'static str }

let dog: Virtual<'_, NamedFns, Dog> = Virtual::new(Dog);
let cat: Virtual<'_, NamedFns, Cat> = Virtual::new(Cat(3));
let pets: [Thin<'_, NamedFns>; 2] = [dog.thin(), cat.thin()];
assert_eq!(size_of::<Thin<'_, NamedFns>>(), size_of::<usize>());
assert_eq!(pets.map(|p| (p.vtable().name)(p.this())), ["dog", "cat"]);
```

## `switch!`：按位置分派封闭集合

宏把 `match` 逐个分支写出来：第 `i` 个分支里，闭包的参数绑定为第 `i` 个类型的虚表常量，所以经它的每次调用都是直接调用、能内联。8 个分支和 100 个分支时都和手写 `match` 一样快（见性能测试）。

```rust
use functable::{FnSet, switch};

trait Insn { fn exec(acc: i64, arg: i64) -> i64; }
struct Add; struct Mul; struct Neg; struct Bad;
impl Insn for Add { fn exec(a: i64, b: i64) -> i64 { a + b } }
impl Insn for Mul { fn exec(a: i64, b: i64) -> i64 { a * b } }
impl Insn for Neg { fn exec(a: i64, _: i64) -> i64 { -a } }
impl Insn for Bad { fn exec(_: i64, _: i64) -> i64 { 0 } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Insn)]
struct InsnFns { exec: fn(i64, i64) -> i64 }

let program = [(0u8, 5), (1, 3), (2, 0), (0, 1)];
let acc = program.iter().fold(1, |acc, &(op, arg)| {
    // 操作码 = 位置；其他操作码执行 `Bad`
    switch!(op, InsnFns, [Add, Mul, Neg], Bad, |v| (v.exec)(acc, arg))
});
assert_eq!(acc, -17);
// 不给默认类型：返回 `Option`，越界为 `None`
assert_eq!(switch!(7u8, InsnFns, [Add, Mul, Neg], |v| (v.exec)(1, 1)), None);
```

## 由类型列表生成跳转表（运行时建表、尾调用）

```rust
use functable::{FnSet, FnSetOf, JumpTable, TypeRow};

trait Insn { fn exec(acc: i64, arg: i64) -> i64; }
struct Add; struct Mul; struct Neg; struct Bad;
impl Insn for Add { fn exec(a: i64, b: i64) -> i64 { a + b } }
impl Insn for Mul { fn exec(a: i64, b: i64) -> i64 { a * b } }
impl Insn for Neg { fn exec(a: i64, _: i64) -> i64 { -a } }
impl Insn for Bad { fn exec(_: i64, _: i64) -> i64 { 0 } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Insn)]
struct InsnFns { exec: fn(i64, i64) -> i64 }

// 操作码 = 在列表里的位置；整张表编译期算好
const OPS: JumpTable<InsnFns, 256> = JumpTable::from_row(
    <functable::types![Add, Mul, Neg] as TypeRow<InsnFns, 256>>::ROW,
    <InsnFns as FnSetOf<Bad>>::OF,
);

let program = [(0u8, 5), (1, 3), (2, 0), (0, 1)];
let acc = program.iter().fold(1, |acc, &(op, arg)| (OPS.byte(op).exec)(acc, arg));
assert_eq!(acc, -17);
assert_eq!((OPS.byte(200).exec)(9, 9), 0); // 未分配的操作码落到兜底项
```

热循环里的封闭集合优先用 `switch!`：经 `JumpTable` 的调用是间接的，处理函数无法内联（操作码可预测时慢 2.2×）。表项要在运行时设置、或者要做尾调用（经 `OPS.byte(op)` 用 `become`）时，才用它。

也可以直接放裸 `fn` 指针：
`const T: JumpTable<fn(&mut Vm), 256> = JumpTable::filled(nop as fn(&mut Vm)).with(1, add);`

## 按键注册表与稳定槽位

```rust
use functable::{FnSet, FnTable};

trait Codec { fn encode(x: u32) -> u32; }
struct Plain; struct Xor;
impl Codec for Plain { fn encode(x: u32) -> u32 { x } }
impl Codec for Xor { fn encode(x: u32) -> u32 { x ^ 0xff } }

#[derive(Clone, Copy, FnSet)]
#[fnset(Codec)]
struct CodecFns { encode: fn(u32) -> u32 }

let mut codecs: FnTable<&str, CodecFns> = FnTable::new();
codecs.register::<Plain>("plain");
codecs.register::<Xor>("xor");

let slot = codecs.slot("xor").unwrap();     // 名字只查一次……
assert_eq!((codecs[slot].encode)(1), 0xfe); // ……热路径按槽位直取
assert!(codecs.get("zip").is_none());
```

## `#[derive(FnSet)]`

派生宏（来自子 crate `functable-macros`，经主包重导出为 `functable::FnSet`）生成 `impl FnSet`
（`Clone`、`Copy` 照常自己派生）；写了 `#[fnset(约束)]` 时再生成泛型实现 `impl<T: 约束> FnSetOf<T>`：

| 字段 | 填入 |
|---|---|
| `name: fn(This<'_>, A..) -> R` | `T::name(&T, a..)` |
| `name: fn(ThisMut<'_>, A..) -> R` | `T::name(&mut T, a..)` |
| `name: fn(A..) -> R` | `T::name(a..)` |
| `#[fnset(method = m)]` | 同上，改调 `T::m` |
| `#[fnset(const = C)]` | `|| T::C` |
| `#[fnset(with = expr)]` | `expr` 原样（可以引用 `T`） |

类型参数默认叫 `T`，要改名就写 `#[fnset(I: Insn)]`；约束随意：`#[fnset(for<'b> Tr<'b>)]`、`#[fnset(Tr + 'static)]`。
约束里写了 `Send` / `Sync` 就决定[线程约束](#多线程)（`#[fnset(Job + Send + Sync)]`）。
不写 `#[fnset(..)]` 时只派生 `FnSet`（约束为 `Local`）。它生成的代码，手写出来是这样：

```rust
use functable::{FnSet, FnSetOf, This, ThisMut};

trait Shape { const SIDES: u32; fn area(&self) -> f64; fn grow(&mut self, by: f64); }

#[derive(Clone, Copy)]
struct ShapeFns { area: fn(This<'_>) -> f64, grow: fn(ThisMut<'_>, f64), sides: fn() -> u32 }
impl FnSet for ShapeFns {
    type Threads = functable::Local;
}
impl<T: Shape> FnSetOf<T> for ShapeFns {
    // SAFETY: 这张表只会和 T 配对
    const VTABLE: &'static Self = &ShapeFns {
        area: |this| T::area(unsafe { this.cast::<T>() }),
        grow: |this, by| T::grow(unsafe { this.cast::<T>() }, by),
        sides: || T::SIDES,
    };
}
```

## 为什么快：让优化器做了什么

分派的开销来自三件事：**编译器看不穿的调用**（不能内联，参数要溢出，一次 call 加一次 return）、**CPU 预测不了的分支**（间接跳转目标随机变化时，本机每次约 5 – 6 ns）、以及**内存**（分配、写入再读回的缓冲区）。crate 的每一部分各去掉其中一项；去不掉的地方，下面的表格也会写明。

### 1. 常量虚表 → 直接调用 → 内联

`<V as FnSetOf<T>>::OF` 是 `const`：`T` 的虚表在编译期就已知。从**常量**里取出函数指针再调用时，LLVM 会把这次读取折叠掉，间接调用就变成对 `T` 那个函数的直接调用，随后像普通调用一样内联：

```text
(<InsnFns as FnSetOf<Add>>::OF.exec)(vm, arg)   // 从常量里读函数指针
  → call Add::exec(vm, arg)                     // 折叠成直接调用
  → Add::exec 的函数体，就地展开                  // 内联，和调用方一起优化
```

前提是调用点上虚表是常量：泛型代码（`fn total<S: Shape>(..)`，按类型单态化）、`switch!` 的分支、批量函数（每种类型一个）都满足。**运行时才读出**的虚表（`Obj`、`Thin`、`JumpTable::byte(op)`）是真正的间接调用：不能内联，代价约等于 `&dyn`。所以快路径都设计成"选类型"只做**一次**（每种类型一次、每个分支一次），逐项执行的代码看到的都是常量。

### 2. `switch!`：把 `match` 写出来，而不是指望优化器拼出来

运行时的下标总得选出一个类型。`switch!(op, V, [T0, T1, …], D, |v| body)` 展开成

```text
match op {
    0 => { let v = <V as FnSetOf<T0>>::OF; body }
    1 => { let v = <V as FnSetOf<T1>>::OF; body }
    …
    _ => { let v = <V as FnSetOf<D>>::OF; body }
}
```

每个分支调用的都是常量（第 1 点），处理函数内联进分支，生成的代码和手写的对操作码 `match` 完全一样。LLVM 接下来怎么编这个 `match`：

| 分支数 | LLVM 生成什么（AArch64，本工具链） | 代价 |
|---|---|---|
| 少（`tests/dispatch.rs` 里 8 个） | 比较树（对操作码二分查找） | 几次比较；操作码有规律时能预测 |
| 多（`tests/big.rs` 里 100 个） | 跳转表：`adr; ldrsw; br` | 一次间接跳转，没有 call；处理函数照样内联 |

Rust 无法强制生成跳转表。用 `-C llvm-args=-min-jump-table-entries=4` 强制后，8 个分支时也没有可测的变化：两种形状每次分派都是一个难以预测的分支。真正起作用的是处理函数被**内联**。

宏处理了两个细节，都经过实测：

- 分支是**逐个写出**的。原先的 `TypeList::dispatch` 靠递归拼出同样的 `match`（`if i == 0 { … } else { Tail::dispatch(i - 1, …) }`），每一层都要 `#[inline(always)]`（换成普通 `#[inline]` 慢 13 %）；即便如此，比较链的布局还是更差，在合并后的程序上比 `match` 慢 46 %。
- 默认类型若也在列表里，宏**只给它留 `_` 分支**。两个函数体相同的分支（`5 => Halt` 和 `_ => Halt`）会让 LLVM 把比较排得更差：3.6 ms 对 2.4 ms。

### 3. `switch!` 什么时候比函数指针表快，什么时候不快

| 操作码流 | `switch!` / `match` | `JumpTable`（间接调用） | 原因 |
|---|---|---|---|
| 可预测（`tests/big.rs` 的循环流） | **0.58 ns / 条** | 1.27 ns / 条 | 两边分支都能预测；`switch!` 内联了处理函数，函数指针表要付 call、return 和寄存器溢出 |
| 100 个目标随机跳 | 6.2 ns / 条 | **5.8 ns / 条** | 两边几乎每次都预测失败；失败的代价（约 5 ns）占大头，内联省下的很少 |

所以：热循环里的封闭集合用 `switch!`；集合在运行时才建、或要做尾调用时用 `JumpTable`。随机的间接分支没有办法变便宜，只能减少分派次数（第 4、5 点）。

### 4. 减少分派次数：超级指令与尾调用

- **超级指令**（`tests/dispatch.rs` 里的窥孔合并）：`Push k; Dup; Mul; Add` → `PushSqAdd k`，`Push 3; Drop` → `PushDrop`。分派次数减少 3.6 – 4 倍，时间也减少 3.7 – 4 倍：收益就是去掉的那部分分派。
- **尾调用**（`become`，nightly）：每个处理函数末尾各自经 `JumpTable` 间接跳到下一个。没有中心循环，每个跳转点在分支预测器里有自己的历史（"线索化代码"效应），像"`PushSqAdd` 后面跟 `PushDrop`"这样的转移能被学会。在解释器基准里最快（2.20 ms，`switch!` 是 2.39）。

### 5. 不逐项分派：按类型存放

`Buckets` 把每种类型的值放在各自的数组里。`#[batch]` 方法**每种类型**只做一次间接调用；里面是单态循环，`T::area` 被内联，循环可以展开和向量化。400 万个形状：打乱的 `enum` 逐个 `match` 要 14.8 ms，按类型只要 1.6 – 2.2 ms。

- 有返回值的方法，结果**每 128 个一块**从栈上的缓冲区交给调用方的闭包（`ThisSlice::map_chunks`）：缓冲区留在 L1 里，闭包（`dyn`）每块调用一次而不是每个值一次。逐块求和还能让编译器保留多个部分和：1.63 ms，比手写的按类型循环（2.13 ms）还快。把每个结果写进输出切片再求和要 2.72 ms（写 8 MB 再读回）。
- 填充：`extend` 只查**一次**类型所在的组，之后就是 `Vec` 的 extend（100 万个值 1.0 ms，和普通 `Vec` 一样）。逐个加入每次都要查一次 `TypeId`（第 4 个组约 1.4 ns，合计 2.4 ms）；不用全局表就做不到 O(1)，所以这条路径删掉了。

### 6. 内存分配：`Split`

`Split` 存放任意类型的闭包，不再每个一个 `Box<dyn FnOnce>`：前 512 字节写进 `Split` 内部的数组（在栈上），每个条目是"指针 + 一个负责执行或析构该闭包的函数指针"，这个条目 `Vec` 就是直接交给执行器的那个（偏移原地换成地址）。8 个任务的 split 只分配一次，原来要 3 – 9 次：每个任务 3.6 ns，原来 14 ns。

### 途中踩到的坑

- **用循环下标当操作数**：处理函数计算 `x * (2K + 1)`、而 `x` 是循环下标时，LLVM 会把它强度削减成每个分支一个归纳变量；100 个分支时它们溢出到栈上（循环里 257 次读、177 次写），`match` 反而比函数指针表慢 3 – 9 倍。解释器的操作数来自内存，基准也照此从内存读。
- **`#[inline]` 只是提示**：跨 crate 的泛型代码能内联，是因为它在调用方的 crate 里单态化；经 trait 的递归每一层都要 `#[inline(always)]`。把代码直接写出来（用宏）比请求内联更可靠。
- **看热点函数，不看总数**：机器有负载时噪声约 ±5 %；上面每个数字都是 7 次取最快、3 轮取中位数。

## 性能测试

只保留快的方案，每项都和普通 `match` / 手写版本对比；更慢的方案（每个对象一次间接调用、`&dyn`、逐个 `push`、结果经大缓冲区、递归展开的类型列表分派）测过之后已从 crate 中删除。

### 环境

| | |
|---|---|
| 机器 | Apple M5 Max，18 核（6 性能核 + 12 能效核），128 GiB，macOS 26.6 |
| 工具链 | `rustc 1.102.0-nightly (064405c5f 2026-12-02)`，`aarch64-apple-darwin` |
| 构建 | `cargo test --release`（默认 release 配置：`opt-level = 3`，无 LTO，16 个代码生成单元） |
| 代码 | functable 0.3.0 |
| 负载 | 测试期间负载均值约 15 – 17（机器上有其他任务）：±5 % 以内视为噪声 |

### 方法

- 每种方式把整个工作量连续跑 7 次，取**最快**的一次（受干扰最少）。整套测试再跑 **3 轮**，表中列出三轮和**中位数**，单位毫秒。
- 输入经过 `std::hint::black_box`，不会在编译期算掉。
- 各方式结果必须一致，由测试断言；小规模的 `*_agree` 测试在每次 `cargo test` 时检查同一点。
- "速度"= 基线中位数 / 该方式中位数：大于 1× 表示比基线快。

### 1. 解释器（`tests/dispatch.rs`）

6 条指令的栈机（`Push`、`Add`、`Mul`、`Dup`、`Drop`、`Halt`）。程序是 `Push 1`，然后 2 000 000 次 `Push k; Dup; Mul; Add; Push 3; Drop`（k = i mod 7），最后 `Halt`：**12 000 002 条指令**。处理函数极小，时间几乎全花在分派上。"ns / 个"按原始的 12 000 002 条指令折算，合并后的程序也一样。

```sh
cargo test --release --features nightly --test dispatch -- --ignored --nocapture
```

| 方式 | 测的是什么 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 个 | 速度 |
|---|---|--:|--:|--:|--:|--:|--:|
| `match` | 对操作码 `match`（基线） | 9.67 | 9.99 | 8.96 | **9.67** | 0.81 | 1.00× |
| `switch` | 对类型列表用 `switch!` | 9.67 | 9.56 | 9.26 | **9.56** | 0.80 | 1.01× |
| `super+match` | 程序先合并成超级指令，再用 `match` 跑（基线） | 2.54 | 2.60 | 2.65 | **2.60** | 0.22 | 3.72× |
| `super+switch` | 合并后用 `switch!` 跑 | 2.39 | 2.37 | 2.47 | **2.39** | 0.20 | 4.05× |
| `super+tail` | 合并后，处理函数之间经 `JumpTable` 用 `become` 互相跳转（nightly） | 2.13 | 2.20 | 2.27 | **2.20** | 0.18 | 4.40× |

- **`switch!` 就是 `match`**：宏把各分支逐个写出，每个分支调用常量虚表，生成的代码和手写 `match` 一样。被它取代的类型列表递归（`TypeList::dispatch`）在合并后的程序上慢 46 %：比较是同样的比较，只是布局更差。默认类型若也在列表里，宏只把它留给 `_`；两个相同的分支同样会慢 46 %。
- **超级指令**减少分派次数：`Push k; Dup; Mul; Add` → `PushSqAdd k`，`Push 3; Drop` → `PushDrop`，每 10 轮 62 → 22 条（程序是刻意挑的，对它有利）。
- **尾调用**（nightly）让每个处理函数各自间接跳到下一个：最快。
- 8 个操作码时 LLVM 把 `match` 编成比较树而不是跳转表；强制建表（`-C llvm-args=-min-jump-table-entries=4`）没有可测的变化。

### 2. 100 个函数的表（`tests/big.rs`）

100 个处理函数 `H<0>` … `H<99>`（代码各不相同），10 000 000 条指令，每条带一个从内存读入的操作数；操作码随机（不可预测）或按 `0, 1, …, 99, 0, …` 循环（可预测）。

```sh
cargo test --release --test big -- --ignored --nocapture
```

| 指令流 | 方式 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 条 | 速度 |
|---|---|--:|--:|--:|--:|--:|--:|
| 随机 | `match`，100 个分支（基线） | 62.85 | 63.66 | 61.52 | **62.85** | 6.29 | 1.00× |
| 随机 | `switch!` | 62.93 | 60.30 | 61.87 | **61.87** | 6.19 | 1.02× |
| 随机 | `JumpTable`（间接调用） | 58.76 | 57.98 | 58.14 | **58.14** | 5.81 | 1.08× |
| 循环 | `match`，100 个分支（基线） | 6.05 | 4.89 | 5.39 | **5.39** | 0.54 | 1.00× |
| 循环 | `switch!` | 5.81 | 5.82 | 5.91 | **5.82** | 0.58 | 0.93× |
| 循环 | `JumpTable`（间接调用） | 12.65 | 12.83 | 12.52 | **12.65** | 1.27 | 0.43× |

- 100 个分支时 LLVM 自己就建跳转表：`match` 和 `switch!` 编成 `adr; ldrsw; br`，`JumpTable` 是一次 `blr` 调用。
- **随机**：每种方式都付一次预测失败的间接跳转（约 6 ns），彼此相差在 8 % 以内。
- **可预测**：`switch!` / `match` 能内联处理函数，比经 `fn` 指针调用快 2.2×。封闭集合用 `switch!`；表在运行时才建好、或要做尾调用时用 `JumpTable`。
- 途中踩到的坑：操作数若用循环下标，LLVM 会把 `x * (2K + 1)` 强度削减成 100 个归纳变量，全部溢出到栈上，`match` / `switch!` 比 `JumpTable` 慢 3 – 9 倍。真实解释器的操作数从内存读入，基准也照此写。

### 3. 异构对象（`tests/objects.rs`）

4 种形状，每种 1 000 000 个（**4 000 000 个对象**），求面积之和。`Shape` 是带 `#[batch] fn area` 的 `#[vtable]` trait。

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| 方式 | 测的是什么 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 个 | 速度 |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | 打乱的 `Vec<enum>`，逐个 `match`（基线） | 14.81 | 14.81 | 14.64 | **14.81** | 3.70 | 1.00× |
| `buckets` | 手写：每种类型一个 `Vec<T>`，各一个循环（参照） | 2.13 | 2.16 | 2.13 | **2.13** | 0.53 | 6.95× |
| `Buckets batch` | `Buckets` + 生成的 `ShapeBatch::area`，结果按块交出 | 1.70 | 1.63 | 1.57 | **1.63** | 0.41 | 9.09× |
| `Buckets slices` | `Buckets::slice::<T>()` 逐类型交给泛型 `sum` | 2.27 | 2.16 | 2.13 | **2.16** | 0.54 | 6.86× |

- **按类型存放**去掉了每个对象一次的间接调用：每种类型一个单态循环。
- **批量调用最快**：结果每 128 个一块，从栈上的缓冲区交出（`ThisSlice::map_chunks`），逐块求和时编译器可以保留多个部分和。原先的形式把每个结果写进输出切片，要 2.72 ms：写 8 MB 再读回来。
- 打乱的 `Obj` / `&dyn`（每个对象约 4.7 ns，每次一个预测失败的调用）和按 `type_key` 排序的 `Obj`（1.3 ns）已从基准删除：改为按类型存放。

填充，四种类型共 1 000 000 个值（`push_timing`）：

| 方式 | 第 1 轮 | 第 2 轮 | 第 3 轮 |
|---|--:|--:|--:|
| 按类型 `Buckets::extend` | 0.97 | 1.17 | 1.11 |
| 手写每种类型一个 `Vec<T>` | 0.98 | 1.02 | 1.06 |

`extend` 每次调用只查一次组，之后就是 `Vec` 的 extend。逐个 `push`（每次查一次 `TypeId`，2.4 ms）已删除。

### 4. `Split`（`tests/split.rs`）

在调用线程上 spawn 并执行极小的任务（只测竞技场，不涉及线程），每个任务的 ns：

| 每次 split 的任务数 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 |
|--:|--:|--:|--:|--:|
| 8 | 3.44 | 3.56 | 3.75 | **3.56** |
| 64 | 3.50 | 3.35 | 3.28 | **3.35** |
| 1 000 | 2.55 | 2.25 | 2.29 | **2.29** |
| 100 000 | 2.38 | 2.36 | 2.16 | **2.36** |

`Split` 以前每个任务一个 `Box<dyn FnOnce>`，分别是 14.2 / 12.8 / 10.2 / 11.0 ns。

### 5. 三个平台：x86_64、aarch64、riscv64

同一份代码（functable 0.3.0）、同样的基准，分别为各目标构建。计时需要真机：x86_64 和 aarch64 实测了速度；riscv64 只做了构建并在 qemu 下运行（全部测试通过；qemu 的计时不代表硬件）。

| | x86_64 | aarch64 | riscv64 |
|---|---|---|---|
| 机器 | Intel Core i5-14600K，Linux（Arch），glibc；绑在一个性能核上（`taskset -c 2`），负载约 1 | Apple M5 Max，macOS 26.6，负载约 15 – 17 | 无真机：`qemu-riscv64`（用户态）只验证正确性 |
| 目标 | `x86_64-unknown-linux-gnu`，交叉编译，链接该机器的 glibc | `aarch64-apple-darwin`（本机） | `riscv64gc-unknown-linux-musl`，静态链接 |
| 测试 | 全部通过 | 全部通过 | 全部通过（含 `become` 尾调用） |

3 轮中位数，每轮 7 次取最快，单位 ms（`Split` 为每个任务的 ns）：

| 基准 | 方式 | x86_64 | aarch64 |
|---|---|--:|--:|
| 解释器（1200 万条） | `match` | 13.51 | 9.67 |
| | `switch!` | 13.16 | 9.56 |
| | `super+match` | 4.11 | 2.60 |
| | `super+switch` | 4.12 | 2.39 |
| | `super+tail`（nightly） | 4.70 | 2.20 |
| 100 个函数，随机（1000 万条） | `match` | 65.94 | 62.85 |
| | `switch!` | 68.26 | 61.87 |
| | `JumpTable` | 60.46 | 58.14 |
| 100 个函数，循环（1000 万条） | `match` | 13.37 | 5.39 |
| | `switch!` | 13.46 | 5.82 |
| | `JumpTable` | 13.00 | 12.65 |
| 异构对象（400 万） | 逐个 `enum` | 20.49 | 14.81 |
| | 手写分桶 | 2.58 | 2.13 |
| | `Buckets` 批量 | 2.47 | 1.63 |
| | `Buckets` 切片 | 2.57 | 2.16 |
| 填充（100 万） | `Buckets::extend` | 0.65 | 1.11 |
| | 每种类型一个 `Vec`，`push` | 1.39 | 约 1.0 |
| `Split`，ns / 个 | 8 个任务 | 5.22 | 3.56 |
| | 64 | 3.59 | 3.35 |
| | 1 000 | 2.53 | 2.29 |
| | 100 000 | 12.00 | 2.36 |

LLVM 在各平台生成的代码（同样的基准用 `--emit=asm` 导出）：

| | x86_64 | aarch64 | riscv64gc |
|---|---|---|---|
| `match` / `switch!`，8 个分支 | 跳转表（`jmpq *`、`.LJTI`） | 比较树 | 跳转表（`.LJTI`、`jr`） |
| `match` / `switch!`，100 个分支 | 跳转表 | 跳转表（`br`） | 跳转表 |
| `match` / `switch!` 里的处理函数 | 内联（无调用） | 内联 | 内联 |
| `JumpTable` | `call *` | `blr` | `jalr` |
| `#[batch]` 的面积循环 | SSE2 `mulpd`（2 × f64） | NEON `fmul v.2d`（2 × f64） | 标量 `fmul.d`；加 `-C target-feature=+v` 后是 RVV `vfmul.vv` |

平台之间的差别：

- **各平台上 `switch!` 都等于 `match`**：指令数相差一两条，时间在噪声以内；宏生成的就是手写的代码。
- **x86_64 在 8 个分支时就建跳转表**，aarch64 用比较树；两种形状下解释器的速度都在噪声以内：一次间接跳转和几次比较的代价差不多。
- **可预测的 100 目标指令流**：在 M5 上 `switch!` / `match` 比函数指针表快 2.2×（内联的功劳）；在 i5-14600K 上三者都是每条约 7 个周期。可能的原因是这颗核的间接分支预测器没能完全学会"同一个跳转点轮流跳 100 个目标"，三种方式付出同样的部分预测失败，内联的收益就看不出来了；那台机器上没有性能计数器可用，未能证实。
- **尾调用**：在 aarch64 上最快，在 x86_64 上比 `super+switch` 慢 14 %。
- **随机目标**：`JumpTable` 的循环代码最短，在两个平台上都领先几个百分点；占大头的是预测失败。
- **内存分配取决于平台**：用 musl 的分配器（`x86_64-unknown-linux-musl`）时，1 000 个任务的 split 每个 14.8 ns，`extend` 2.4 ms；换成 glibc 后是 2.5 ns 和 0.65 ms。glibc 把超过 mmap 阈值的块直接交给内核，所以 100 000 个任务的 split（每轮约 3 MB 的条目和闭包）要付缺页的代价：每个 12 ns，macOS 上是 2.4 ns。
- **riscv64gc 基线没有向量单元**：除非目标启用 `v`，批量循环是标量的。

复现方法：`cargo test --release --features nightly --target <三元组> --no-run`，把测试二进制拷到目标机器，逐个用 `--ignored --nocapture --test-threads 1` 运行（CPU 有大小核时绑在一个核上）。

### 怎么选

| 场景 | 用什么 |
|---|---|
| 基于 trait 的逻辑，有的地方知道具体类型、有的地方不知道 | `#[vtable]` + 泛型函数：知道的地方单态化，不知道的地方用 `Obj` |
| 少数几种类型的大量对象 | `Buckets`（`extend`），再用 `#[batch]` 方法或按类型取切片 |
| 按标签 / 操作码挑选的封闭类型集合 | `switch!` |
| 操作码流，可用 nightly | 超级指令 + 经 `JumpTable` 的尾调用 |
| 开放集合 / 插件，表在运行时建 | `JumpTable` / `FnTable` |

## `no_std`

crate 是 `#![no_std]`。关闭默认特性后既不需要 `std` 也不需要 `alloc`：虚表、句柄、`switch!`、类型列表、`JumpTable`、`Execute` 都能用。`alloc` 特性（默认开启）再加上 `Buckets`、`FnTable`、`Executor` 和 `Split`。CI 在没有 `std` 的 `thumbv7em-none-eabihf` 上分别编译这两种配置。

```toml
functable = { version = "0.3", default-features = false }                      # 只用 core
functable = { version = "0.3", default-features = false, features = ["alloc"] } # 加上 alloc
```

## 校验

`cargo test`（README 里的例子都是 doctest）、`cargo clippy --all-targets`（pedantic 零警告）、
`cargo +nightly miri test`（unsafe 部分无 UB）。每次打发布标签时，CI 还会在 aarch64 Linux 上原生运行测试、在 riscv64 上用 qemu 运行测试，并在没有 `std` 的 `thumbv7em-none-eabihf` 上分别编译带与不带 `alloc` 的配置。
