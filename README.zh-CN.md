# functable

[English](README.md)

在 Rust 里手写函数指针表：虚函数表、跳转表、按键注册表。`no_std`，不用 `dyn`，不用 `static` 全局变量。

| 组件 | 作用 |
|---|---|
| `FnSet` | 虚表：字段全是 `fn` 指针的 `Copy` 结构体 |
| `#[derive(Clone, Copy, FnSet)]` | 生成 `FnSet` 和泛型 `FnSetOf<T>` 实现，不用写 `unsafe` |
| `FnSetOf<T>` | 给类型 `T` 填表；`const VTABLE: &'static Self` 是编译期常量，同一个 `T` 全程序只有一份 |
| `This` / `ThisMut` | 虚函数收到的擦除后的接收者，`unsafe cast::<T>()` 还原 |
| `Obj` / `ObjMut` | 胖指针 `(数据, &虚表)`：手写的 `&dyn` |
| `Virtual` / `Thin` / `ThinMut` | C++ vptr 布局：虚表指针存在对象前面，句柄只有一个字长 |
| `TypeList` / `TypeRow` / `types!` | 编译期类型列表；位置即编号，`ROW` 是编译期算好的虚表数组 |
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

## 分派耗时

`cargo test --release --test dispatch -- --ignored --nocapture`：同一个栈机解释器（1200 万条指令）用五种方式分派，
Apple 芯片上一次的结果：

| 分派方式 | 耗时 |
|---|---|
| `match` | 7.6 ms |
| 预解码成 `fn` 指针 | 12.8 ms |
| `JumpTable` | 13.2 ms |
| `Thin` | 13.8 ms |
| `&dyn` | 13.9 ms |

处理函数小到能内联时 `match` 最快；查表的几种方式都要一次间接调用，和 `&dyn` 相当。
表的好处在可控：虚表里放哪些函数自己定、编号稠密、编译期建表、句柄可以只占一个字长。

## 校验

`cargo test`（README 里的例子都是 doctest）、`cargo clippy --all-targets`（pedantic 零警告）、
`cargo +nightly miri test`（unsafe 部分无 UB）。
