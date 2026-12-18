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
| `TypeList` / `TypeRow` / `types!` | 编译期类型列表；位置即编号，`ROW` 是编译期算好的虚表数组，`dispatch` 展开成内联的 `match` |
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
b.push(Square(1.0)); b.push(Circle(1.0)); b.push(Square(2.0));
let mut out = vec![0.0; b.len()];
ShapeBatch::scaled(&b, 10.0, &mut out);            // `ShapeBatch` 由宏生成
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
| `trait ShapeBatch` 及其对 `Buckets<ShapeVtable>` 的实现 | 有 `#[batch]` 方法时生成；`&self` 方法把每个值的结果写进 `out`，`&mut self` 方法原地执行；参数会传给每个值，所以必须是 `Copy` |
| `type Threads` | 由父 trait 决定，见[多线程](#多线程) |

规则与 `dyn` 相同：不带 `self` 的方法、泛型方法、签名里用到 `Self` 的方法进不了虚表，给它加 `where Self: Sized`
和默认实现即可（句柄使用默认实现）。关联常量需要默认值。表的条目若不是"一个方法一项"（如跳转表里不带接收者的函数、
来自多个 trait 的条目），用 `#[derive(FnSet)]`。

## 多线程

擦除类型的同时，编译器也就不知道它是否 `Send` / `Sync` 了，所以每张表都要声明自己接纳什么样的类型：
`type Threads = Threads<SEND, SYNC>`。句柄只接受满足条件的类型（在值进入句柄时检查：`Obj::new`、`Buckets::push` 等），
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
for i in 0..1000 { b.push(Counter(i)); }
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
（作用域式 `spawn`）是执行器要实现的接口；执行器本身在别处（如 `moremath` 的 `ThreadSingle` / `ThreadMulti`）。
`Split` 存任务不用 `Box<dyn FnOnce>`：所有闭包依次写进同一块竞技场内存，每个配一个单态化的函数指针来执行（对齐超过
16 字节的闭包改为装箱）。

```rust
use functable::{Execute, Executor, Split};

struct InOrder; // 最简单的执行器：所有任务在调用线程上执行
impl Executor for InOrder {
    fn threads(&self) -> usize { 1 }
    fn execute<'x, 't, E: Execute<'t>>(&'x self, tasks: Vec<E>) -> Vec<E::Output> {
        tasks.into_iter().map(Execute::execute).collect()
    }
}

let mut parts = [0u64; 4];
InOrder.split(|s: &mut Split<'_>| {
    for (i, p) in parts.iter_mut().enumerate() {
        s.spawn(move || *p = i as u64 * 10);
    }
});
assert_eq!(parts, [0, 10, 20, 30]);
```

闭包的前 512 字节放在栈上，条目表就是交给执行器的那个 `Vec`，所以一次普通的 split 只分配一次内存。在调用线程上 spawn
并执行极小的任务，竞技场对比每任务一个 `Box<dyn FnOnce>`（`cargo test --release --test split -- --ignored --nocapture`，
7 次取最快，两轮）：

| 每次 split 的任务数 | 竞技场 | `Box<dyn FnOnce>` | 速度 |
|--:|--:|--:|--:|
| 8 | 3.6 – 3.9 ns / 个 | 14.2 – 14.5 ns / 个 | 3.8× |
| 64 | 3.7 – 3.8 | 12.8 – 13.1 | 3.4× |
| 1 000 | 2.4 – 2.5 | 10.2 – 10.6 | 4.2× |
| 100 000 | 2.3 – 2.5 | 11.0 – 11.7 | 4.7× |

省下的时间（8 个任务的 split 约 85 ns）相比唤醒线程仍然很小；split 很频繁或一次分出很多小任务时才明显。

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

## 由类型列表生成跳转表（字节码分派）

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

## 性能测试

### 环境

| | |
|---|---|
| 机器 | Apple M5 Max，18 核（6 性能核 + 12 能效核），128 GiB，macOS 26.6 |
| 工具链 | `rustc 1.102.0-nightly (064405c5f 2026-12-02)`，`aarch64-apple-darwin` |
| 构建 | `cargo test --release`（默认 release 配置：`opt-level = 3`，无 LTO，16 个代码生成单元） |
| 代码 | functable 0.2.0 |
| 负载 | 测量期间负载平均值约 17 – 20（机器上有别的任务）：±1 ms 以内视为噪声 |

### 方法

- 每种方式把整份工作连续跑 7 次，报告**最快**一次（受干扰最少）。整组测试再重复 **3 轮**，表里列出三轮数据和**中位数**，单位毫秒。
- 输入经过 `std::hint::black_box`，避免编译期算掉。
- 所有方式结果必须一致（`25999976` / `143500000`），由测试断言；规模 1 000 的 `*_agree` 测试在每次 `cargo test` 时做同样的检查。
- "速度 /" 一列 = 基准中位数 / 该方式中位数，大于 1× 表示比基准快。

### 1. 解释器（`tests/dispatch.rs`）

一个 6 条指令的栈机（`Push`、`Add`、`Mul`、`Dup`、`Drop`、`Halt`）。程序是 `Push 1`，接着 2 000 000 遍
`Push k; Dup; Mul; Add; Push 3; Drop`（k = i mod 7），最后 `Halt`：共 **12 000 002 条指令**。处理函数极小（对
`Vec<i64>` 压栈或出栈），耗时几乎全在分派上：这是间接调用最吃亏、内联最占便宜的情形。
"ns / 个"按原始的 12 000 002 条指令折算，合并后的程序也一样（衡量的是单位工作量的成本，不是每条实际执行的指令）。

```sh
cargo test --release --features nightly --test dispatch -- --ignored --nocapture
```

| 方式 | 测的是什么 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 个 | 速度 / `match` |
|---|---|--:|--:|--:|--:|--:|--:|
| `match` | 对操作码 `match`，处理函数内联 | 8.64 | 8.82 | 9.45 | **8.82** | 0.74 | 1.00× |
| `jump` | 中心循环里 `JumpTable::byte` 查表 + 间接调用 | 14.06 | 14.53 | 13.76 | **14.06** | 1.17 | 0.63× |
| `threaded` | 程序预解码成 `fn` 指针，循环里间接调用 | 13.71 | 13.69 | 14.01 | **13.71** | 1.14 | 0.64× |
| `dyn` | 每条指令一个 `&dyn Trait` | 14.64 | 14.74 | 15.43 | **14.74** | 1.23 | 0.60× |
| `thin` | 每条指令一个单字长 `Thin` 句柄 | 14.76 | 14.71 | 14.68 | **14.71** | 1.23 | 0.60× |
| `typelist` | ① `TypeList::dispatch`：展开成 `match`，虚表为常量 | 9.27 | 9.37 | 9.06 | **9.27** | 0.77 | 0.95× |
| `super+match` | ③ 合并后的程序，用 `match` 跑 | 2.38 | 2.37 | 2.54 | **2.38** | 0.20 | 3.71× |
| `super+jump` | ③ 合并后的程序，用 `JumpTable` 跑 | 2.95 | 2.94 | 2.85 | **2.94** | 0.24 | 3.00× |
| `super+typelist` | ③ 合并后的程序，用 `TypeList::dispatch` 跑 | 3.47 | 3.32 | 3.52 | **3.47** | 0.29 | 2.54× |
| `tail` | ② 处理函数之间 `become` 尾调用 | 10.49 | 10.42 | 10.20 | **10.42** | 0.87 | 0.85× |
| `super+tail` | ② + ③ | 2.29 | 2.22 | 2.13 | **2.22** | 0.18 | 3.98× |

结论：

- **凡是间接调用，代价都差不多**（`jump`、`threaded`、`dyn`、`thin`：13.7 – 14.7 ms，每条约 1.1 – 1.2 ns）：贵在调用本身（保存寄存器、调用、返回，以及分支预测器只能从一个位置看到的跳转），而不在于怎么找到目标。手写虚表和 `&dyn` 一样快，并不更快。
- **① `TypeList::dispatch`** 与 `match` 只差约 6 %（9.3 对 8.8 ms），因为每个分支调用的是**常量**函数指针，优化器会把它变成直接调用并内联。它需要 `#[inline(always)]`：换成普通 `#[inline]` 实测慢约 13 %。
- **② 尾调用**去掉了中心循环：10.4 ms，比 `jump` 快 1.35×，仍不及 `match`（经过表跳转，处理函数之间无法互相内联）。
- **③ 超级指令**减少分派次数：`Push k; Dup; Mul; Add` → `PushSqAdd k`，`Push 3; Drop` → `PushDrop`，每轮 6 条变 2 条（10 轮从 62 条变 22 条）。这是有意挑的有利程序；实际收益大致等于省掉的分派比例。
- **② + ③** 最快（2.2 ms）：分派更少，每次都直接跳到下一个处理函数。

### 2. 异构对象（`tests/objects.rs`）

4 种形状（`Square`、`Circle`、`Rect`、`Tri`），每种 1 000 000 个，共 **4 000 000 个对象**，用固定种子的 xorshift
打乱，求面积和。`Shape` 是带 `#[batch] fn area` 的 `#[vtable]` trait。每个对象的工作只有一两次乘法，所以成本同样在调用，以及乱序时分支预测失败。

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| 方式 | 测的是什么 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 个 | 速度 / `obj` |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | 乱序 `Vec<enum>`，逐个 `match` | 14.53 | 15.00 | 15.03 | **15.00** | 3.75 | 1.25× |
| `dyn` | 乱序 `Vec<&dyn Shape>` | 18.67 | 19.20 | 18.51 | **18.67** | 4.67 | 1.00× |
| `obj` | 乱序 `Vec<Obj>`，泛型 `sum` 经 `impl Shape for Obj` 调用 | 18.52 | 18.73 | 19.31 | **18.73** | 4.68 | 1.00× |
| `obj sorted` | ④ 同上，按 `type_key` 排序 | 5.34 | 5.70 | 5.27 | **5.34** | 1.33 | 3.51× |
| `buckets` | ④ 手写：每种类型一个 `Vec<T>`，各跑单态循环 | 2.13 | 2.13 | 2.13 | **2.13** | 0.53 | 8.79× |
| `Buckets batch` | ④ 库的 `Buckets` + 生成的 `ShapeBatch::area` 写入缓冲区，再求和 | 2.72 | 2.69 | 2.82 | **2.72** | 0.68 | 6.89× |
| `Buckets slices` | ④ 库的 `Buckets::slice::<T>()` 逐类型交给泛型 `sum` | 2.13 | 2.13 | 2.13 | **2.13** | 0.53 | 8.78× |

结论：

- **乱序时间接跳转约 3/4 预测失败**（4 个目标等概率）：`dyn` 和 `Obj` 都是每个对象约 4.7 ns（泛型代码经生成的 `impl Shape for Obj` 调用，与 `&dyn` 代价相同）。`enum` + `match` 快一些（3.75 ns），但同样要付不可预测分支的代价。
- **④ 按 `type_key` 排序**（在计时之外做一次）调用不变，但变成 4 段同一目标的长串：分支能预测，快 3.5×。同一类型内部对象仍是打乱的内存顺序，所以收益来自预测，不是局部性。
- **④ 按类型存放**彻底去掉间接调用：每种类型的值用单态循环求和，编译器能内联并向量化，约快 8.8×。库的 `Buckets` 把按类型取出的切片交给泛型代码时，与手写版本完全相同（2.13 ms）；生成的批量调用 `ShapeBatch::area` 略慢（2.72 ms），因为它先把每个值的结果写进缓冲区，再第二遍求和。

填充（`push_timing`，四种类型共 1 000 000 个值，7 次取最快，两轮）：

| 方式 | 耗时 |
|---|--:|
| `Buckets::push`，类型交错 | 2.40 – 2.57 ms |
| `Buckets` 按类型 `extend` | 1.01 – 1.06 ms |
| 手写每种类型一个 `Vec<T>` | 1.02 ms |

`push` 每次都按 `TypeId` 查找值所在的组（第 4 个组约 1.4 ns）；`extend` 每批只查一次，与普通 `Vec` 一样快。

### 怎么选

| 情形 | 用法 |
|---|---|
| 围绕一个 trait 的逻辑，有的地方知道类型、有的地方不知道 | `#[vtable]` + 泛型函数：知道类型处单态化，不知道处用 `Obj` |
| 少数几种类型的大量对象 | `Buckets`：按类型取切片交给泛型代码，或用 `#[batch]` 方法；必须混放时按 `type_key` 排序 `Obj` |
| 类型集合小而封闭，热循环 | `TypeList::dispatch`（或直接 `match`） |
| 操作码流，可用 nightly | 经 `JumpTable` 尾调用，再加超级指令 |
| 开放集合 / 插件，需要表 | `JumpTable` / `FnTable`；成本 ≈ `&dyn` |

## 校验

`cargo test`（README 里的例子都是 doctest）、`cargo clippy --all-targets`（pedantic 零警告）、
`cargo +nightly miri test`（unsafe 部分无 UB）。
