# functable

[中文](README.zh-CN.md)

Hand-written function-pointer tables for Rust: vtables, jump tables, keyed registries.
`no_std`, no `dyn`, no `static` globals.

| piece | what it is |
|---|---|
| `#[vtable]` | on a trait: its vtable, the trait implemented for the handles, batch calls: generic code takes concrete types and handles alike |
| `FnSet` | the vtable: a `Copy` struct whose fields are `fn` pointers |
| `#[derive(FnSet)]` | writes `FnSet` and the blanket `FnSetOf<T>` for you, no `unsafe` |
| `FnSetOf<T>` | fills it for `T`; `const VTABLE: &'static Self` is a compile-time constant, one copy per `T` |
| `This` / `ThisMut` | the erased receiver a vtable function gets; `unsafe cast::<T>()` turns it back |
| `Obj` / `ObjMut` | fat pointer `(data, &vtable)`: a hand-made `&dyn`; `type_key` to sort / group by type |
| `Virtual` / `Thin` / `ThinMut` | C++ `vptr` layout: the vtable pointer sits in front of the value, handles are one word |
| `TypeList` / `TypeRow` / `types!` | compile-time list of types; position = id, `ROW` = the vtables as a const array, `dispatch` = inlined `match` |
| `JumpTable<V, N>` | dense `[V; N]`, buildable in a `const`; with `N = 256`, `byte(u8)` has no bounds check |
| `Buckets<V>` (`alloc`) | values stored by type: typed slices for generic code, one indirect call per type for batch calls |
| `Threads<SEND, SYNC>` | which types a set admits, hence which handles cross threads |
| `Execute` / `Executor` / `Split` (`alloc`) | the interface executors implement; `Split` stores tasks in an arena, no `Box<dyn>` |
| `FnTable<K, V>` / `Slot` (`alloc`) | run-time registry (plugins, names read from files); slots are stable for hot paths |

## `#[vtable]`: one trait, static and dynamic dispatch

Put `#[vtable]` on a trait and **generic code takes both** a concrete type (monomorphised, inlined)
and a handle (dynamic, through a hand-written vtable). Write the logic once as `fn f<S: Shape>`;
it stays on the fast path wherever the type is known, and pays for a function pointer only where it
is not.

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
assert_eq!(total(&squares), 5.0);                  // static: monomorphised

let c = Circle(1.0);
let mixed: [Obj<'_, ShapeVtable>; 2] = [Obj::new(&squares[0]), Obj::new(&c)];
assert_eq!(total(&mixed), 4.0);                    // dynamic: the same function

// batch: values stored by type, one indirect call per type, a monomorphised loop inside
let mut b: Buckets<ShapeVtable> = Buckets::new();
b.push(Square(1.0)); b.push(Circle(1.0)); b.push(Square(2.0));
let mut out = vec![0.0; b.len()];
ShapeBatch::scaled(&b, 10.0, &mut out);            // `ShapeBatch` is generated
assert_eq!(out, [10.0, 40.0, 30.0]);               // bucket order: squares, then circles
assert_eq!(total(b.slice::<Square>()), 5.0);       // typed access: monomorphised
```

What it generates for `trait Shape`:

| item | what |
|---|---|
| `ShapeVtable` | the vtable: one field per method (`This` / `ThisMut` receiver), plus `<m>_batch` per `#[batch]` method |
| `impl FnSetOf<T: Shape>` | fills it; adds `T: 'static` when a method returns a borrow of `self` |
| `impl Shape for ObjMut / ThinMut` | always |
| `impl Shape for Obj / Thin` | when every method takes `&self` (they only lend `&T`) |
| `trait ShapeBatch` for `Buckets<ShapeVtable>` | when a method has `#[batch]`; `&self` methods write one result per value into `out`, `&mut self` methods run in place; arguments go to every value, so they must be `Copy` |
| `type Threads` | from the supertraits, see [Threads](#threads) |

The rules are those of `dyn`: a method without `self`, a generic method, or one using `Self` in its
signature cannot be in the vtable; give it `where Self: Sized` and a default body (the handles use
the default). Consts need a default. For a table that is not one entry per method (functions
without receiver, as in a jump table, or entries from several traits), use `#[derive(FnSet)]`.

## Threads

Erasing the type erases what the compiler knows about `Send` / `Sync`, so every set declares which
types it admits: `type Threads = Threads<SEND, SYNC>`. Handles accept only such types (checked
where a value enters: `Obj::new`, `Buckets::push`, ...) and in return cross threads like the
reference they stand for:

| handle | `Send` when | `Sync` when |
|---|---|---|
| `Obj`, `Thin`, `Bucket` (like `&T`) | `SYNC` | `SYNC` |
| `ObjMut`, `ThinMut`, `BucketMut` (like `&mut T`) | `SEND` | `SYNC` |
| `Buckets` (owns `T`s) | `SEND` | `SYNC` |

`#[vtable]` reads the constraint off the supertraits (`trait Job: Send + Sync`), `#[derive(FnSet)]`
off its bound (`#[fnset(Job + Send + Sync)]`); without them it is `Local`: every type admitted,
handles stay on their thread. Vtables themselves are immutable constants: nothing to lock.

Parallel batch work: split one type's values into chunks and run each on a scoped thread.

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

## Executors

`Execute` (one task), `Executor` (runs a batch, outputs in task order, `execute_ordered` streams
them) and `Split` (scope-style `spawn`) are the interface executors implement; the executors
themselves live elsewhere (e.g. `moremath`'s `ThreadSingle` / `ThreadMulti`). `Split` keeps its
tasks without `Box<dyn FnOnce>`: every closure is written into one arena next to the others, with
a monomorphised function pointer to run it (closures aligned above 16 bytes are boxed).

```rust
use functable::{Execute, Executor, Split};

struct InOrder; // the simplest executor: every task on the calling thread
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

The first 512 bytes of closures stay on the stack, and the list of entries is the very `Vec`
handed to the executor, so a typical split allocates once. Spawning and running tiny tasks on
the calling thread, arena vs one `Box<dyn FnOnce>` per task
(`cargo test --release --test split -- --ignored --nocapture`, best of 7, two runs):

| tasks per split | arena | `Box<dyn FnOnce>` | speed |
|--:|--:|--:|--:|
| 8 | 3.6 – 3.9 ns / task | 14.2 – 14.5 ns / task | 3.8× |
| 64 | 3.7 – 3.8 | 12.8 – 13.1 | 3.4× |
| 1 000 | 2.4 – 2.5 | 10.2 – 10.6 | 4.2× |
| 100 000 | 2.3 – 2.5 | 11.0 – 11.7 | 4.7× |

The saving (≈ 85 ns for a split of 8) is still small next to waking a thread; it counts when
splits are frequent or hand out many small tasks.

The sections below are the layers `#[vtable]` is built on.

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
`Send` / `Sync` among the bounds set the [thread constraint](#threads) (`#[fnset(Job + Send + Sync)]`).
Without `#[fnset(..)]` only `FnSet` is derived (with `Local`). What it generates, written by hand:

```rust
use functable::{FnSet, FnSetOf, This, ThisMut};

trait Shape { const SIDES: u32; fn area(&self) -> f64; fn grow(&mut self, by: f64); }

#[derive(Clone, Copy)]
struct ShapeFns { area: fn(This<'_>) -> f64, grow: fn(ThisMut<'_>, f64), sides: fn() -> u32 }
impl FnSet for ShapeFns {
    type Threads = functable::Local;
}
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
| code | functable 0.2.0 |
| load | load average ≈ 17 – 20 during the runs (other jobs on the machine): treat ±1 ms as noise |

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
| `match` | Rust `match` on the opcode, handlers inlined | 8.64 | 8.82 | 9.45 | **8.82** | 0.74 | 1.00× |
| `jump` | `JumpTable::byte` lookup + indirect call from a central loop | 14.06 | 14.53 | 13.76 | **14.06** | 1.17 | 0.63× |
| `threaded` | program pre-decoded to `fn` pointers, indirect call from a loop | 13.71 | 13.69 | 14.01 | **13.71** | 1.14 | 0.64× |
| `dyn` | `&dyn Trait` per instruction | 14.64 | 14.74 | 15.43 | **14.74** | 1.23 | 0.60× |
| `thin` | one-word `Thin` handle per instruction | 14.76 | 14.71 | 14.68 | **14.71** | 1.23 | 0.60× |
| `typelist` | ① `TypeList::dispatch`: unrolled `match`, constant vtables | 9.27 | 9.37 | 9.06 | **9.27** | 0.77 | 0.95× |
| `super+match` | ③ fused program, run by `match` | 2.38 | 2.37 | 2.54 | **2.38** | 0.20 | 3.71× |
| `super+jump` | ③ fused program, run by `JumpTable` | 2.95 | 2.94 | 2.85 | **2.94** | 0.24 | 3.00× |
| `super+typelist` | ③ fused program, run by `TypeList::dispatch` | 3.47 | 3.32 | 3.52 | **3.47** | 0.29 | 2.54× |
| `tail` | ② `become` tail call from handler to handler | 10.49 | 10.42 | 10.20 | **10.42** | 0.87 | 0.85× |
| `super+tail` | ② + ③ | 2.29 | 2.22 | 2.13 | **2.22** | 0.18 | 3.98× |

What the numbers say:

- **Every indirect-call way costs about the same** (`jump`, `threaded`, `dyn`, `thin`: 13.7 – 14.7 ms,
  ≈ 1.1 – 1.2 ns per instruction): the price is the call itself (spill, call, return, and a
  branch the predictor sees from one site), not how the target is found. A hand-written vtable
  is as fast as `&dyn`, not faster.
- **① `TypeList::dispatch`** gets within ~6 % of `match` (9.3 vs 8.8 ms) because each arm calls a
  *constant* function pointer, which the optimiser turns into a direct, inlined call. It needs
  `#[inline(always)]`: with plain `#[inline]` it measured ~13 % slower.
- **② tail calls** remove the central loop: 10.4 ms, 1.35× faster than `jump`, still behind
  `match` (the handlers cannot be inlined into each other through a table).
- **③ superinstructions** reduce the number of dispatches: `Push k; Dup; Mul; Add` → `PushSqAdd k`
  and `Push 3; Drop` → `PushDrop`, so each 6-op iteration becomes 2 ops (62 → 22 for 10
  iterations). This is a deliberately favourable program; the gain in practice is roughly the
  fraction of dispatches removed.
- **② + ③** is the fastest (2.2 ms): fewer dispatches, each a direct jump to the next handler.

### 2. Heterogeneous objects (`tests/objects.rs`)

Four shape types (`Square`, `Circle`, `Rect`, `Tri`), 1 000 000 of each, **4 000 000 objects**,
shuffled with a fixed-seed xorshift; the bench sums their areas. `Shape` is a `#[vtable]` trait
with `#[batch] fn area`. The work per item is a multiply or two, so the cost is again the call
and, when shuffled, the mispredicted branch.

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| way | what it measures | run 1 | run 2 | run 3 | median | ns / item | speed vs `obj` |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | `Vec<enum>` shuffled, `match` per item | 14.53 | 15.00 | 15.03 | **15.00** | 3.75 | 1.25× |
| `dyn` | `Vec<&dyn Shape>` shuffled | 18.67 | 19.20 | 18.51 | **18.67** | 4.67 | 1.00× |
| `obj` | `Vec<Obj>` shuffled, generic `sum` through `impl Shape for Obj` | 18.52 | 18.73 | 19.31 | **18.73** | 4.68 | 1.00× |
| `obj sorted` | ④ the same, sorted by `type_key` | 5.34 | 5.70 | 5.27 | **5.34** | 1.33 | 3.51× |
| `buckets` | ④ hand-written: one `Vec<T>` per type, a monomorphic loop each | 2.13 | 2.13 | 2.13 | **2.13** | 0.53 | 8.79× |
| `Buckets batch` | ④ library `Buckets` + generated `ShapeBatch::area` into a buffer, then summed | 2.72 | 2.69 | 2.82 | **2.72** | 0.68 | 6.89× |
| `Buckets slices` | ④ library `Buckets::slice::<T>()` per type into the generic `sum` | 2.13 | 2.13 | 2.13 | **2.13** | 0.53 | 8.78× |

What the numbers say:

- **Shuffled, the indirect branch mispredicts** about 3 times in 4 (four equally likely
  targets): ≈ 4.7 ns per object for `dyn` and `Obj` alike (generic code calling through the
  generated `impl Shape for Obj` costs the same as `&dyn`). `enum` + `match` is faster (3.75 ns)
  but still pays the unpredictable branch.
- **④ sorting by `type_key`** (done once outside the timed loop) keeps the same calls but in four
  long runs of one target: the branch predicts, 3.5× faster. Within one type the objects stay in
  shuffled memory order, so the gain is from prediction, not locality.
- **④ storing by type** removes the indirect call altogether: each type's values are summed by a
  monomorphic loop the compiler inlines and vectorises, ≈ 8.8× faster. The library's `Buckets`
  matches the hand-written version exactly (2.13 ms) when its typed slices go to generic code;
  the generated batch call `ShapeBatch::area` costs a little more (2.72 ms) because it writes one
  result per value into a buffer that is then summed in a second pass.

Filling (`push_timing`, 1 000 000 values of the four types, best of 7, two runs):

| way | time |
|---|--:|
| `Buckets::push`, types interleaved | 2.40 – 2.57 ms |
| `Buckets` `extend` per type | 1.01 – 1.06 ms |
| one `Vec<T>` per type by hand | 1.02 ms |

`push` finds the value's group by `TypeId` every time (≈ 1.4 ns for the fourth group);
`extend` finds it once per batch and is as fast as a plain `Vec`.

### Choosing

| situation | use |
|---|---|
| logic over a trait, type known in some places and not in others | `#[vtable]` + generic functions: monomorphised where known, `Obj` where not |
| many objects of a few types | `Buckets`: typed slices into generic code, or `#[batch]` methods; sorting `Obj`s by `type_key` if they must stay mixed |
| small closed set of types, hot loop | `TypeList::dispatch` (or a plain `match`) |
| opcode stream, nightly available | tail calls through a `JumpTable`, plus superinstructions |
| open set / plugins, needs a table | `JumpTable` / `FnTable`; cost ≈ `&dyn` |

## Checks

`cargo test` (README examples are doctests), `cargo clippy --all-targets` (pedantic, no warnings),
`cargo +nightly miri test` (no UB in the unsafe parts).
