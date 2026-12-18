# functable

[中文](README.zh-CN.md)

Hand-written function-pointer tables for Rust: vtables, jump tables, keyed registries.
`no_std`, no `dyn`, no `static` globals.

| piece | what it is |
|---|---|
| `FnSet` | the vtable: a `Copy` struct whose fields are `fn` pointers |
| `#[derive(Clone, Copy, FnSet)]` | writes `FnSet` and the blanket `FnSetOf<T>` for you, no `unsafe` |
| `FnSetOf<T>` | fills it for `T`; `const VTABLE: &'static Self` is a compile-time constant, one copy per `T` |
| `This` / `ThisMut` | the erased receiver a vtable function gets; `unsafe cast::<T>()` turns it back |
| `Obj` / `ObjMut` | fat pointer `(data, &vtable)`: a hand-made `&dyn`; `type_key` to sort / group by type |
| `Virtual` / `Thin` / `ThinMut` | C++ `vptr` layout: the vtable pointer sits in front of the value, handles are one word |
| `TypeList` / `TypeRow` / `types!` | compile-time list of types; position = id, `ROW` = the vtables as a const array, `dispatch` = inlined `match` |
| `JumpTable<V, N>` | dense `[V; N]`, buildable in a `const`; with `N = 256`, `byte(u8)` has no bounds check |
| `FnTable<K, V>` / `Slot` (`alloc`) | run-time registry (plugins, names read from files); slots are stable for hot paths |

## Vtable and fat pointer

```rust
use functable::{FnSet, Obj, This};

trait Shape { fn area(&self) -> f64; }
struct Square(f64);
struct Circle(f64);
impl Shape for Square { fn area(&self) -> f64 { self.0 * self.0 } }
impl Shape for Circle { fn area(&self) -> f64 { 3.0 * self.0 * self.0 } }

/// The vtable: one field per function; the derive fills it for every `Shape`.
#[derive(Clone, Copy, FnSet)]
#[fnset(Shape)]
struct ShapeFns { area: fn(This<'_>) -> f64 }

let (sq, ci) = (Square(2.0), Circle(1.0));
let shapes: [Obj<'_, ShapeFns>; 2] = [Obj::new(&sq), Obj::new(&ci)];
let total: f64 = shapes.iter().map(|o| { let (v, this) = o.parts(); (v.area)(this) }).sum();
assert_eq!(total, 7.0);
```

## One-word handles (`vptr` in front of the value)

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

## Jump table from a type list (bytecode dispatch)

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

let slot = codecs.slot("xor").unwrap();     // look the name up once…
assert_eq!((codecs[slot].encode)(1), 0xfe); // …then index by slot on the hot path
assert!(codecs.get("zip").is_none());
```

## `#[derive(Clone, Copy, FnSet)]`

The derive (from the `functable-macros` sub-crate, re-exported as `functable::FnSet`) writes
`impl FnSet` (derive `Clone` and `Copy` beside it) and, given `#[fnset(Bound)]`,
the blanket `impl<T: Bound> FnSetOf<T>`:

| field | filled with |
|---|---|
| `name: fn(This<'_>, A..) -> R` | `T::name(&T, a..)` |
| `name: fn(ThisMut<'_>, A..) -> R` | `T::name(&mut T, a..)` |
| `name: fn(A..) -> R` | `T::name(a..)` |
| `#[fnset(method = m)]` | as above, calling `T::m` |
| `#[fnset(const = C)]` | `|| T::C` |
| `#[fnset(with = expr)]` | `expr` (may name `T`) |

The parameter is `T` unless named (`#[fnset(I: Insn)]`); bounds are free: `#[fnset(for<'b> Tr<'b>)]`,
`#[fnset(Tr + 'static)]`.
Without `#[fnset(..)]` only `FnSet` is derived. What it generates, written by hand:

```rust
use functable::{FnSet, FnSetOf, This, ThisMut};

trait Shape { const SIDES: u32; fn area(&self) -> f64; fn grow(&mut self, by: f64); }

#[derive(Clone, Copy)]
struct ShapeFns { area: fn(This<'_>) -> f64, grow: fn(ThisMut<'_>, f64), sides: fn() -> u32 }
impl FnSet for ShapeFns {}
impl<T: Shape> FnSetOf<T> for ShapeFns {
    // SAFETY: this vtable is only ever paired with a `T`.
    const VTABLE: &'static Self = &ShapeFns {
        area: |this| T::area(unsafe { this.cast::<T>() }),
        grow: |this, by| T::grow(unsafe { this.cast::<T>() }, by),
        sides: || T::SIDES,
    };
}
```

## Making dispatch fast

Two benches, both with `--ignored --nocapture` in release, best of 7 on Apple silicon.

**Interpreter** (`tests/dispatch.rs`, 12M instructions;
`cargo test --release --features nightly --test dispatch -- --ignored --nocapture`):

| way | time |
|---|---|
| `match` (baseline) | 7.7 ms |
| `JumpTable` lookup from a central loop | 13.3 ms |
| `&dyn` / `Thin` / pre-decoded `fn` pointers | 12.8 – 14.0 ms |
| ① `TypeList::dispatch` | 8.3 ms |
| ② tail calls (`become`, nightly) | 9.9 ms |
| ③ superinstructions + `match` | 2.3 ms |
| ③ superinstructions + `JumpTable` | 2.8 ms |
| ② + ③ | 2.1 ms |

1. **`TypeList::dispatch(i, |v| ..)`** unrolls the type list into a `match` whose arms see a
   *constant* vtable, so the calls become direct and the handlers inline: `match` speed while
   keeping "opcode = position in the list". Best for a small closed set.
2. **Tail calls**: no central loop; each handler finishes by looking up the next one and
   `become`s it (guaranteed tail call, nightly `explicit_tail_calls`). Every handler gets its
   own indirect jump, which predicts better. The table is still a `JumpTable` built from a type
   list; see `tests/dispatch/tail.rs`.
3. **Superinstructions**: a peephole pass fuses frequent sequences (`Push k; Dup; Mul; Add` →
   one op) so there are fewer dispatches. The gain scales with how much the program fuses: here
   62 → 22 instructions per 10 iterations, a deliberately favourable case.

**Heterogeneous objects** (`tests/objects.rs`, 4M shapes of 4 types, shuffled, summed by area;
`cargo test --release --test objects -- --ignored --nocapture`):

| way | time |
|---|---|
| `enum` + `match` | 14.4 ms |
| `&dyn`, shuffled | 19.0 ms |
| `Obj`, shuffled | 21.7 ms |
| ④ `Obj` sorted by `Obj::type_key` | 6.9 ms |
| ④ one `Vec<T>` per type, a loop each | 2.2 ms |

4. **Group by type**: sorting by `type_key` turns a random indirect branch into long runs of one
   target, which predicts (3.2×); storing each type in its own `Vec<T>` removes the indirect call
   altogether and lets each loop inline and vectorise (10×).

## Checks

`cargo test` (README examples are doctests), `cargo clippy --all-targets` (pedantic, no warnings),
`cargo +nightly miri test` (no UB in the unsafe parts).
