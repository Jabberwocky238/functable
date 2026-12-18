# functable

在 Rust 里手写函数指针表：虚函数表、跳转表、按键注册表。`no_std`，不用 `dyn`，不用 `static` 全局变量。
脱胎于 `mliruno/crates/moremath/src/function_pointer.rs`（`FnSet` / `FnSetOf` / `FnTable`）。

| 组件 | 作用 |
|---|---|
| `FnSet` | 虚表：字段全是 `fn` 指针的 `Copy` 结构体 |
| `FnSetOf<T>` | 给类型 `T` 填表；`const VTABLE: &'static Self` 编译期常量，同一个 `T` 全程序只有一份 |
| `This` / `ThisMut` | 虚函数收到的擦除后的接收者，`unsafe cast::<T>()` 还原 |
| `Obj` / `ObjMut` | 胖指针 `(数据, &虚表)`：手写的 `&dyn` |
| `Virtual` / `Thin` / `ThinMut` | C++ vptr 布局：虚表指针存在对象前面，句柄只有一个字长 |
| `TypeList` / `TypeRow` / `types!` | 编译期类型列表；下标即类型编号，`ROW` 是编译期算好的虚表数组 |
| `JumpTable<V, N>` | 稠密 `[V; N]`，可在 `const` 里构造；`N = 256` 时 `byte(u8)` 无边界检查 |
| `FnTable<K, V>` / `Slot`（`alloc`） | 运行期注册表（插件、文件里读到的名字），`Slot` 稳定，热路径按槽位直取 |

## 和 moremath 版的区别

- 必填项从 `const OF: Self` 换成了 `const VTABLE: &'static Self`，`OF` 由它解引用得到。原因：泛型 `V`
  下编译器没法提升 `&V::OF`（不知道 `V` 有没有内部可变性），只能由写具体类型的实现者来提升。
- 新增擦除接收者（`This`）、胖指针（`Obj`）、单字句柄（`Thin`）、类型列表、编译期跳转表。
- `FnTable` 的位置从 `usize` 换成 `Slot` 新类型，并补上 `update`、`values`、`Index<Slot>`。

## 例子

```rust
use functable::{FnSet, FnSetOf, JumpTable, TypeRow};

trait Insn { fn exec(acc: i64, arg: i64) -> i64; }
struct Add; struct Mul; struct Bad;
impl Insn for Add { fn exec(a: i64, b: i64) -> i64 { a + b } }
impl Insn for Mul { fn exec(a: i64, b: i64) -> i64 { a * b } }
impl Insn for Bad { fn exec(_: i64, _: i64) -> i64 { 0 } }

#[derive(Clone, Copy)]
struct InsnFns { exec: fn(i64, i64) -> i64 }
impl FnSet for InsnFns {}
impl<T: Insn> FnSetOf<T> for InsnFns {
    const VTABLE: &'static Self = &InsnFns { exec: T::exec };
}

// 操作码 = 在列表里的位置；整张表编译期算好
const OPS: JumpTable<InsnFns, 256> = JumpTable::from_row(
    <functable::types![Add, Mul] as TypeRow<InsnFns, 256>>::ROW,
    <InsnFns as FnSetOf<Bad>>::OF,
);
```

`cargo run --release --example dispatch`：同一个栈机解释器分别用 `match` / 跳转表 / 预解码函数指针 /
`&dyn` / `Thin` 分派，对比耗时。

## 校验

`cargo test`、`cargo clippy --all-targets`（pedantic 零警告）、`cargo +nightly miri test`（unsafe 部分无 UB）。
