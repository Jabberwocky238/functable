# functable

[English](README.md)

在 Rust 里手写函数指针表：虚函数表、跳转表、按键注册表。`no_std`，不用 `dyn`，不用 `static` 全局变量。

| 组件 | 作用 |
|---|---|
| `FnSet` | 虚表：字段全是 `fn` 指针的 `Copy` 结构体 |
| `#[derive(Clone, Copy, FnSet)]` | 生成 `FnSet` 和泛型 `FnSetOf<T>` 实现，不用写 `unsafe` |
| `FnSetOf<T>` | 给类型 `T` 填表；`const VTABLE: &'static Self` 是编译期常量，同一个 `T` 全程序只有一份 |
| `This` / `ThisMut` | 虚函数收到的擦除后的接收者，`unsafe cast::<T>()` 还原 |
| `Obj` / `ObjMut` | 胖指针 `(数据, &虚表)`：手写的 `&dyn`；`type_key` 用于按类型排序 / 分组 |
| `Virtual` / `Thin` / `ThinMut` | C++ vptr 布局：虚表指针存在对象前面，句柄只有一个字长 |
| `TypeList` / `TypeRow` / `types!` | 编译期类型列表；位置即编号，`ROW` 是编译期算好的虚表数组，`dispatch` 展开成内联的 `match` |
| `JumpTable<V, N>` | 稠密 `[V; N]`，可在 `const` 里构造；`N = 256` 时 `byte(u8)` 无边界检查 |
| `FnTable<K, V>` / `Slot`（`alloc`） | 运行期注册表（插件、文件里读到的名字），槽位稳定，热路径按槽位直取 |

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
不写 `#[fnset(..)]` 时只派生 `FnSet`。它生成的代码，手写出来是这样：

```rust
use functable::{FnSet, FnSetOf, This, ThisMut};

trait Shape { const SIDES: u32; fn area(&self) -> f64; fn grow(&mut self, by: f64); }

#[derive(Clone, Copy)]
struct ShapeFns { area: fn(This<'_>) -> f64, grow: fn(ThisMut<'_>, f64), sides: fn() -> u32 }
impl FnSet for ShapeFns {}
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
| 代码 | 提交 `d9b8d93` |
| 负载 | 测量期间负载平均值约 11（机器上有别的任务）：±1 ms 以内视为噪声 |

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
| `match` | 对操作码 `match`，处理函数内联 | 8.05 | 8.32 | 9.95 | **8.32** | 0.69 | 1.00× |
| `jump` | 中心循环里 `JumpTable::byte` 查表 + 间接调用 | 14.33 | 13.76 | 14.08 | **14.08** | 1.17 | 0.59× |
| `threaded` | 程序预解码成 `fn` 指针，循环里间接调用 | 13.80 | 13.19 | 13.25 | **13.25** | 1.10 | 0.63× |
| `dyn` | 每条指令一个 `&dyn Trait` | 14.57 | 14.48 | 14.75 | **14.57** | 1.21 | 0.57× |
| `thin` | 每条指令一个单字长 `Thin` 句柄 | 14.35 | 14.58 | 13.85 | **14.35** | 1.20 | 0.58× |
| `typelist` | ① `TypeList::dispatch`：展开成 `match`，虚表为常量 | 9.00 | 9.00 | 8.12 | **9.00** | 0.75 | 0.92× |
| `super+match` | ③ 合并后的程序，用 `match` 跑 | 2.37 | 2.44 | 2.44 | **2.44** | 0.20 | 3.41× |
| `super+jump` | ③ 合并后的程序，用 `JumpTable` 跑 | 2.86 | 2.83 | 2.84 | **2.84** | 0.24 | 2.93× |
| `super+typelist` | ③ 合并后的程序，用 `TypeList::dispatch` 跑 | 3.31 | 3.08 | 3.52 | **3.31** | 0.28 | 2.51× |
| `tail` | ② 处理函数之间 `become` 尾调用 | 10.36 | 10.39 | 10.03 | **10.36** | 0.86 | 0.80× |
| `super+tail` | ② + ③ | 2.20 | 2.20 | 2.13 | **2.20** | 0.18 | 3.79× |

结论：

- **凡是间接调用，代价都差不多**（`jump`、`threaded`、`dyn`、`thin`：13.3 – 14.6 ms，每条约 1.1 – 1.2 ns）：贵在调用本身（保存寄存器、调用、返回，以及分支预测器只能从一个位置看到的跳转），而不在于怎么找到目标。手写虚表和 `&dyn` 一样快，并不更快。
- **① `TypeList::dispatch`** 与 `match` 只差约 8 %（9.0 对 8.3 ms），因为每个分支调用的是**常量**函数指针，优化器会把它变成直接调用并内联。它需要 `#[inline(always)]`：换成普通 `#[inline]` 实测是 9.4 ms。
- **② 尾调用**去掉了中心循环：10.4 ms，比 `jump` 快 1.36×，仍不及 `match`（经过表跳转，处理函数之间无法互相内联）。
- **③ 超级指令**减少分派次数：`Push k; Dup; Mul; Add` → `PushSqAdd k`，`Push 3; Drop` → `PushDrop`，每轮 6 条变 2 条（10 轮从 62 条变 22 条）。这是有意挑的有利程序；实际收益大致等于省掉的分派比例。
- **② + ③** 最快（2.2 ms）：分派更少，每次都直接跳到下一个处理函数。

### 2. 异构对象（`tests/objects.rs`）

4 种形状（`Square`、`Circle`、`Rect`、`Tri`），每种 1 000 000 个，共 **4 000 000 个对象**，用固定种子的 xorshift
打乱，求面积和。每个对象的工作只有一两次乘法，所以成本同样在调用，以及乱序时分支预测失败。

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| 方式 | 测的是什么 | 第 1 轮 | 第 2 轮 | 第 3 轮 | 中位数 | ns / 个 | 速度 / `obj` |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | 乱序 `Vec<enum>`，逐个 `match` | 14.55 | 14.56 | 14.76 | **14.56** | 3.64 | 1.49× |
| `dyn` | 乱序 `Vec<&dyn Shape>` | 18.59 | 18.71 | 18.66 | **18.66** | 4.66 | 1.16× |
| `obj` | 乱序 `Vec<Obj>` | 21.68 | 21.27 | 21.86 | **21.68** | 5.42 | 1.00× |
| `obj sorted` | ④ 按 `type_key` 排序的 `Vec<Obj>` | 6.18 | 6.52 | 7.00 | **6.52** | 1.63 | 3.33× |
| `buckets` | ④ 每种类型一个 `Vec<T>`，各跑一个单态循环 | 2.12 | 2.19 | 2.12 | **2.12** | 0.53 | 10.21× |

结论：

- **乱序时间接跳转约 3/4 预测失败**（4 个目标等概率）：`dyn` / `Obj` 每个对象 4.7 – 5.4 ns。`enum` + `match` 快一些（3.6 ns），但同样要付不可预测分支的代价。
- **④ 按 `type_key` 排序**（`sort_by_key(|o| o.type_key())`，在计时之外做一次）调用不变，但变成 4 段同一目标的长串：分支能预测，快 3.3×。同一类型内部对象仍是打乱的内存顺序，所以收益来自预测，不是局部性。
- **④ 按类型分桶**彻底去掉间接调用：每个 `Vec<T>` 用单态循环求和，编译器能内联并向量化，比乱序 `Obj` 快 10×。
- 这里乱序的 `Obj` 比乱序的 `&dyn` 慢约 16 %，原因尚未调查。

### 怎么选

| 情形 | 用法 |
|---|---|
| 类型集合小而封闭，热循环 | `TypeList::dispatch`（或直接 `match`） |
| 操作码流，可用 nightly | 经 `JumpTable` 尾调用，再加超级指令 |
| 开放集合 / 插件，需要表 | `JumpTable` / `FnTable`；成本 ≈ `&dyn` |
| 少数几种类型的大量对象 | 按 `type_key` 排序，更好的是每种类型一个 `Vec<T>` |

## 校验

`cargo test`（README 里的例子都是 doctest）、`cargo clippy --all-targets`（pedantic 零警告）、
`cargo +nightly miri test`（unsafe 部分无 UB）。
