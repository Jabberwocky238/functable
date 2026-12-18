# functable

[中文](README.zh-CN.md)

Hand-written function-pointer tables for Rust: vtables, jump tables, keyed registries.
`no_std`, no `dyn`, no `static` globals.

| piece | what it is |
|---|---|
| `FnSet` | the vtable: a `Copy` struct whose fields are `fn` pointers |
| `FnSetOf<T>` | fills it for `T`; `const VTABLE: &'static Self` is a compile-time constant, one copy per `T` |
| `This` / `ThisMut` | the erased receiver a vtable function gets; `unsafe cast::<T>()` turns it back |
| `Obj` / `ObjMut` | fat pointer `(data, &vtable)`: a hand-made `&dyn` |
| `Virtual` / `Thin` / `ThinMut` | C++ `vptr` layout: the vtable pointer sits in front of the value, handles are one word |
| `TypeList` / `TypeRow` / `types!` | compile-time list of types; position = id, `ROW` = the vtables as a const array |
| `JumpTable<V, N>` | dense `[V; N]`, buildable in a `const`; with `N = 256`, `byte(u8)` has no bounds check |
| `FnTable<K, V>` / `Slot` (`alloc`) | run-time registry (plugins, names read from files); slots are stable for hot paths |

## Vtable and fat pointer

```rust
use functable::{FnSet, FnSetOf, Obj, This};

trait Shape { fn area(&self) -> f64; }
struct Square(f64);
struct Circle(f64);
impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
impl Shape for Circle { fn area(&self) -> f64 { 3.0 * self.0 * self.0 } }

/// The vtable: one field per function.
#[derive(Clone, Copy)]
struct ShapeFns { area: fn(This<'_>) -> f64 }
impl FnSet for ShapeFns {}

/// Filled for every `Shape` at once.
impl<T: Shape> FnSetOf<T> for ShapeFns {
    // SAFETY: this vtable is only ever paired with a `T`.
    const VTABLE: &'static Self = &ShapeFns { area: |this| unsafe { this.cast::<T>() }.area() };
}

let (sq, ci) = (Square(2.0), Circle(1.0));
let shapes: [Obj<'_, ShapeFns>; 2] = [Obj::new(&sq), Obj::new(&ci)];
let total: f64 = shapes.iter().map(|o| { let (v, this) = o.parts(); (v.area)(this) }).sum();
assert_eq!(total, 7.0);
```

## One-word handles (`vptr` in front of the value)

```rust
use functable::{FnSet, FnSetOf, Thin, This, Virtual};

trait Named { fn name(&self) -> &'static str; }
struct Dog;
struct Cat(u8);
impl Named for Dog { fn name(&self) -> &'static str { "dog" } }
impl Named for Cat { fn name(&self) -> &'static str { "cat" } }

#[derive(Clone, Copy)]
struct NamedFns { name: fn(This<'_>) -> &'static str }
impl FnSet for NamedFns {}
impl<T: Named> FnSetOf<T> for NamedFns {
    // SAFETY: only paired with a `T`.
    const VTABLE: &'static Self = &NamedFns { name: |this| unsafe { this.cast::<T>() }.name() };
}

let dog: Virtual<'_, NamedFns, Dog> = Virtual::new(Dog);
let cat: Virtual<'_, NamedFns, Cat> = Virtual::new(Cat(3));
let pets: [Thin<'_, NamedFns>; 2] = [dog.thin(), cat.thin()];
assert_eq!(size_of::<Thin<'_, NamedFns>>(), size_of::<usize>());
assert_eq!(pets.map(|p| (p.vtable().name)(p.this())), ["dog", "cat"]);
```

## Jump table from a type list (bytecode dispatch)

```rust
use functable::{FnSet, FnSetOf, JumpTable, TypeRow};

trait Insn { fn exec(acc: i64, arg: i64) -> i64; }
struct Add; struct Mul; struct Neg; struct Bad;
impl Insn for Add { fn exec(a: i64, b: i64) -> i64 { a + b } }
impl Insn for Mul { fn exec(a: i64, b: i64) -> i64 { a * b } }
impl Insn for Neg { fn exec(a: i64, _: i64) -> i64 { -a } }
impl Insn for Bad { fn exec(_: i64, _: i64) -> i64 { 0 } }

#[derive(Clone, Copy)]
struct InsnFns { exec: fn(i64, i64) -> i64 }
impl FnSet for InsnFns {}
impl<T: Insn> FnSetOf<T> for InsnFns {
    const VTABLE: &'static Self = &InsnFns { exec: T::exec };
}

// opcode = position in the list; the whole table is computed at compile time
const OPS: JumpTable<InsnFns, 256> = JumpTable::from_row(
    <functable::types![Add, Mul, Neg] as TypeRow<InsnFns, 256>>::ROW,
    <InsnFns as FnSetOf<Bad>>::OF,
);

let program = [(0u8, 5), (1, 3), (2, 0), (0, 1)];
let acc = program.iter().fold(1, |acc, &(op, arg)| (OPS.byte(op).exec)(acc, arg));
assert_eq!(acc, -17);
assert_eq!((OPS.byte(200).exec)(9, 9), 0); // unassigned opcodes hit the fallback
```

A table of bare `fn` pointers works too:
`const T: JumpTable<fn(&mut Vm), 256> = JumpTable::filled(nop as fn(&mut Vm)).with(1, add);`

## Keyed registry with stable slots

```rust
use functable::{FnSet, FnSetOf, FnTable};

trait Codec { fn encode(x: u32) -> u32; }
struct Plain; struct Xor;
impl Codec for Plain { fn encode(x: u32) -> u32 { x } }
impl Codec for Xor { fn encode(x: u32) -> u32 { x ^ 0xff } }

#[derive(Clone, Copy)]
struct CodecFns { encode: fn(u32) -> u32 }
impl FnSet for CodecFns {}
impl<T: Codec> FnSetOf<T> for CodecFns {
    const VTABLE: &'static Self = &CodecFns { encode: T::encode };
}

let mut codecs: FnTable<&str, CodecFns> = FnTable::new();
codecs.register::<Plain>("plain");
codecs.register::<Xor>("xor");

let slot = codecs.slot("xor").unwrap();     // look the name up once…
assert_eq!((codecs[slot].encode)(1), 0xfe); // …then index by slot on the hot path
assert!(codecs.get("zip").is_none());
```

## Dispatch timing

`cargo test --release --test dispatch -- --ignored --nocapture` runs one stack-machine
interpreter (12M instructions) dispatched five ways; one run on Apple silicon:

| dispatch | time |
|---|---|
| `match` | 7.6 ms |
| pre-decoded `fn` pointers | 12.8 ms |
| `JumpTable` | 13.2 ms |
| `Thin` | 13.8 ms |
| `&dyn` | 13.9 ms |

`match` wins when the handlers are small enough to inline; the table-based ways cost an
indirect call, like `&dyn`. What the tables buy is control: the vtable holds exactly the
functions you choose, ids are dense, tables are built at compile time, and handles can be one word.

## Checks

`cargo test` (README examples are doctests), `cargo clippy --all-targets` (pedantic, no warnings),
`cargo +nightly miri test` (no UB in the unsafe parts).
