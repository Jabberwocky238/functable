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

## `#[derive(FnSet)]`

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

## Benchmarks

### Environment

| | |
|---|---|
| machine | Apple M5 Max, 18 cores (6 performance + 12 efficiency), 128 GiB, macOS 26.6 |
| toolchain | `rustc 1.102.0-nightly (064405c5f 2026-12-02)`, `aarch64-apple-darwin` |
| build | `cargo test --release` (default release profile: `opt-level = 3`, no LTO, 16 codegen units) |
| code | commit `d9b8d93` |
| load | load average ≈ 11 during the runs (other jobs on the machine): treat ±1 ms as noise |

### Method

- Each way runs its whole workload 7 times in a row; the **best** of the 7 is reported (the
  least disturbed run). The whole bench was then run **3 times**; the tables list all three
  and their **median**, in milliseconds.
- The input goes through `std::hint::black_box`, so nothing is computed at compile time.
- Every way must produce the same result (`25999976` / `143500000`), asserted by the test; the
  small `*_agree` tests check the same at size 1 000 on every `cargo test`.
- "speed vs" is median(baseline) / median(way): above 1× is faster than the baseline.

### 1. Interpreter (`tests/dispatch.rs`)

A stack machine with 6 instructions (`Push`, `Add`, `Mul`, `Dup`, `Drop`, `Halt`). The program is
`Push 1`, then 2 000 000 times `Push k; Dup; Mul; Add; Push 3; Drop` (k = i mod 7), then `Halt`:
**12 000 002 instructions**. The handlers are tiny (a push or pop on a `Vec<i64>`), so the time is
dominated by dispatch: the worst case for indirect calls and the best case for inlining.
"ns / item" divides by the 12 000 002 original instructions, also for the fused programs (it is
the cost per unit of work, not per executed op).

```sh
cargo test --release --features nightly --test dispatch -- --ignored --nocapture
```

| way | what it measures | run 1 | run 2 | run 3 | median | ns / item | speed vs `match` |
|---|---|--:|--:|--:|--:|--:|--:|
| `match` | Rust `match` on the opcode, handlers inlined | 8.05 | 8.32 | 9.95 | **8.32** | 0.69 | 1.00× |
| `jump` | `JumpTable::byte` lookup + indirect call from a central loop | 14.33 | 13.76 | 14.08 | **14.08** | 1.17 | 0.59× |
| `threaded` | program pre-decoded to `fn` pointers, indirect call from a loop | 13.80 | 13.19 | 13.25 | **13.25** | 1.10 | 0.63× |
| `dyn` | `&dyn Trait` per instruction | 14.57 | 14.48 | 14.75 | **14.57** | 1.21 | 0.57× |
| `thin` | one-word `Thin` handle per instruction | 14.35 | 14.58 | 13.85 | **14.35** | 1.20 | 0.58× |
| `typelist` | ① `TypeList::dispatch`: unrolled `match`, constant vtables | 9.00 | 9.00 | 8.12 | **9.00** | 0.75 | 0.92× |
| `super+match` | ③ fused program, run by `match` | 2.37 | 2.44 | 2.44 | **2.44** | 0.20 | 3.41× |
| `super+jump` | ③ fused program, run by `JumpTable` | 2.86 | 2.83 | 2.84 | **2.84** | 0.24 | 2.93× |
| `super+typelist` | ③ fused program, run by `TypeList::dispatch` | 3.31 | 3.08 | 3.52 | **3.31** | 0.28 | 2.51× |
| `tail` | ② `become` tail call from handler to handler | 10.36 | 10.39 | 10.03 | **10.36** | 0.86 | 0.80× |
| `super+tail` | ② + ③ | 2.20 | 2.20 | 2.13 | **2.20** | 0.18 | 3.79× |

What the numbers say:

- **Every indirect-call way costs about the same** (`jump`, `threaded`, `dyn`, `thin`: 13.3 – 14.6 ms,
  ≈ 1.1 – 1.2 ns per instruction): the price is the call itself (spill, call, return, and a
  branch the predictor sees from one site), not how the target is found. A hand-written vtable
  is as fast as `&dyn`, not faster.
- **① `TypeList::dispatch`** gets within ~8 % of `match` (9.0 vs 8.3 ms) because each arm calls a
  *constant* function pointer, which the optimiser turns into a direct, inlined call. It needs
  `#[inline(always)]`: with plain `#[inline]` it measured 9.4 ms.
- **② tail calls** remove the central loop: 10.4 ms, 1.36× faster than `jump`, still behind
  `match` (the handlers cannot be inlined into each other through a table).
- **③ superinstructions** reduce the number of dispatches: `Push k; Dup; Mul; Add` → `PushSqAdd k`
  and `Push 3; Drop` → `PushDrop`, so each 6-op iteration becomes 2 ops (62 → 22 for 10
  iterations). This is a deliberately favourable program; the gain in practice is roughly the
  fraction of dispatches removed.
- **② + ③** is the fastest (2.2 ms): fewer dispatches, each a direct jump to the next handler.

### 2. Heterogeneous objects (`tests/objects.rs`)

Four shape types (`Square`, `Circle`, `Rect`, `Tri`), 1 000 000 of each, **4 000 000 objects**,
shuffled with a fixed-seed xorshift; the bench sums their areas. Here the work per item is a
multiply or two, so the cost is again the call and, when shuffled, the mispredicted branch.

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| way | what it measures | run 1 | run 2 | run 3 | median | ns / item | speed vs `obj` |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | `Vec<enum>` shuffled, `match` per item | 14.55 | 14.56 | 14.76 | **14.56** | 3.64 | 1.49× |
| `dyn` | `Vec<&dyn Shape>` shuffled | 18.59 | 18.71 | 18.66 | **18.66** | 4.66 | 1.16× |
| `obj` | `Vec<Obj>` shuffled | 21.68 | 21.27 | 21.86 | **21.68** | 5.42 | 1.00× |
| `obj sorted` | ④ `Vec<Obj>` sorted by `type_key` | 6.18 | 6.52 | 7.00 | **6.52** | 1.63 | 3.33× |
| `buckets` | ④ one `Vec<T>` per type, a monomorphic loop each | 2.12 | 2.19 | 2.12 | **2.12** | 0.53 | 10.21× |

What the numbers say:

- **Shuffled, the indirect branch mispredicts** about 3 times in 4 (four equally likely
  targets): 4.7 – 5.4 ns per object for `dyn` / `Obj`. `enum` + `match` is faster (3.6 ns)
  but still pays the unpredictable branch.
- **④ sorting by `type_key`** (`sort_by_key(|o| o.type_key())`, done once outside the timed
  loop) leaves the same calls but in four long runs of one target: the branch predicts,
  3.3× faster. Within one type the objects stay in shuffled memory order, so the gain is from
  prediction, not locality.
- **④ per-type buckets** remove the indirect call altogether: each `Vec<T>` is summed by a
  monomorphic loop the compiler inlines and vectorises, 10× faster than shuffled `Obj`.
- Shuffled `Obj` is ~16 % slower than shuffled `&dyn` here; not investigated yet.

### Choosing

| situation | use |
|---|---|
| small closed set of types, hot loop | `TypeList::dispatch` (or a plain `match`) |
| opcode stream, nightly available | tail calls through a `JumpTable`, plus superinstructions |
| open set / plugins, needs a table | `JumpTable` / `FnTable`; cost ≈ `&dyn` |
| many objects of a few types | sort by `type_key`, or better keep one `Vec<T>` per type |

## Checks

`cargo test` (README examples are doctests), `cargo clippy --all-targets` (pedantic, no warnings),
`cargo +nightly miri test` (no UB in the unsafe parts).
