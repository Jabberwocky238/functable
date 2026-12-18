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

## `#[derive(Clone, Copy, FnSet)]`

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

## 让分派更快

两组测量，都是 release 下加 `--ignored --nocapture`，Apple 芯片上 7 次取最快。

**解释器**（`tests/dispatch.rs`，1200 万条指令；
`cargo test --release --features nightly --test dispatch -- --ignored --nocapture`）：

| 方式 | 耗时 |
|---|---|
| `match`（基准） | 7.7 ms |
| 中心循环里查 `JumpTable` | 13.3 ms |
| `&dyn` / `Thin` / 预解码成 `fn` 指针 | 12.8 – 14.0 ms |
| ① `TypeList::dispatch` | 8.3 ms |
| ② 尾调用（`become`，nightly） | 9.9 ms |
| ③ 超级指令 + `match` | 2.3 ms |
| ③ 超级指令 + `JumpTable` | 2.8 ms |
| ② + ③ | 2.1 ms |

1. **`TypeList::dispatch(i, |v| ..)`** 把类型列表展开成 `match`，每个分支拿到的是**常量**虚表，
   调用变成直接调用、处理函数被内联：速度接近 `match`，同时保留"操作码 = 列表里的位置"。适合小而封闭的集合。
2. **尾调用**：去掉中心循环，每个处理函数执行完自己查下一条并 `become` 过去（保证尾调用，nightly 的
   `explicit_tail_calls`）。每个处理函数有自己的间接跳转，分支预测更准。表仍是由类型列表生成的
   `JumpTable`，见 `tests/dispatch/tail.rs`。
3. **超级指令**：先用窥孔把常见序列合并（`Push k; Dup; Mul; Add` → 一条），分派次数变少。收益取决于程序能合并多少：
   这里每 10 轮从 62 条变成 22 条，是有意挑的有利情形。

**异构对象**（`tests/objects.rs`，4 种形状共 400 万个，打乱后求面积和；
`cargo test --release --test objects -- --ignored --nocapture`）：

| 方式 | 耗时 |
|---|---|
| `enum` + `match` | 14.4 ms |
| `&dyn`，乱序 | 19.0 ms |
| `Obj`，乱序 | 21.7 ms |
| ④ `Obj` 按 `Obj::type_key` 排序 | 6.9 ms |
| ④ 每种类型一个 `Vec<T>`，各跑一个循环 | 2.2 ms |

4. **按类型分组**：按 `type_key` 排序后，随机的间接跳转变成同一目标的长串，分支能预测（快 3.2×）；
   每种类型存进自己的 `Vec<T>` 则彻底没有间接调用，循环可以内联、向量化（快 10×）。

## 校验

`cargo test`（README 里的例子都是 doctest）、`cargo clippy --all-targets`（pedantic 零警告）、
`cargo +nightly miri test`（unsafe 部分无 UB）。
