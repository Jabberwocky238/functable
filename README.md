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
| `switch!` | a closed list of types dispatched by position: a literal `match`, handlers inlined |
| `TypeList` / `TypeRow` / `types!` | compile-time list of types; position = id, `ROW` = the vtables as a const array |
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
b.extend([Square(1.0), Square(2.0)]); b.extend([Circle(1.0)]); // one group lookup per batch
let mut out = Vec::new();
ShapeBatch::scaled(&b, 10.0, |xs| out.extend_from_slice(xs)); // `ShapeBatch` is generated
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
| `trait ShapeBatch` for `Buckets<ShapeVtable>` | when a method has `#[batch]`; `&self` methods hand their results to a closure a chunk at a time (from a buffer on the stack), `&mut self` methods run in place; arguments go to every value, so they must be `Copy` |
| `type Threads` | from the supertraits, see [Threads](#threads) |

The rules are those of `dyn`: a method without `self`, a generic method, or one using `Self` in its
signature cannot be in the vtable; give it `where Self: Sized` and a default body (the handles use
the default). Consts need a default. For a table that is not one entry per method (functions
without receiver, as in a jump table, or entries from several traits), use `#[derive(FnSet)]`.

## Threads

Erasing the type erases what the compiler knows about `Send` / `Sync`, so every set declares which
types it admits: `type Threads = Threads<SEND, SYNC>`. Handles accept only such types (checked
where a value enters: `Obj::new`, `Buckets::extend`, ...) and in return cross threads like the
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

## Executors

`Execute` (one task), `Executor` (runs a batch, outputs in task order, `execute_ordered` streams
them) and `Split` (scope-style `spawn`) are the interface. Two executors implement it:
`SingleThreadExecutor` (the calling thread, `alloc`) and `MultiThreadExecutor` (a lock-free thread
pool, `std`). `Split` keeps its
tasks without `Box<dyn FnOnce>`: every closure is written into one arena next to the others, with
a monomorphised function pointer to run it (closures aligned above 16 bytes are boxed).

```rust
use std::sync::atomic::{AtomicU64, Ordering};
use functable::{After, Executor, SingleThreadExecutor, Split};

let exec = SingleThreadExecutor; // or MultiThreadExecutor::default(), with the feature `std`

// A batch: outputs in task order
let squares = exec.execute((0..4u64).map(|i| move || i * i).collect());
assert_eq!(squares, [0, 1, 4, 9]);

// Inside a task: pass the executor by reference, and split / execute there as anywhere
fn fill(exec: &(impl Executor + Sync), out: &mut [u64]) {
    if out.len() <= 2 {
        return out.fill(1);
    }
    let (a, b) = out.split_at_mut(out.len() / 2);
    exec.split(|s: &mut Split<'_>| {
        s.spawn(move || fill(exec, a)); // a subtask, free to split further
        s.spawn(move || fill(exec, b));
    });
}
let mut out = [0; 16];
fill(&exec, &mut out);
assert_eq!(out, [1; 16]);

// Adding tasks: spawn in loops and branches; all go to the executor once the closure returns
let mut parts = [0u64; 4];
exec.split(|s| {
    for (i, p) in parts.iter_mut().enumerate() {
        if i != 2 {
            s.spawn(move || *p = i as u64 * 10);
        }
    }
});
assert_eq!(parts, [0, 10, 0, 30]);

// A task with dependencies: After wraps any task; no execute or depend to write
let (rate, loads) = (&AtomicU64::new(0), &AtomicU64::new(0));
const RATE: u64 = 1; // the key stands for the work "load rate"
let mut tasks: Vec<_> = (1..=3u64).map(|n| After::new(move || n * rate.load(Ordering::Acquire))).collect();
for t in &mut tasks {
    // add a dependency, any time before the batch is handed over
    t.depend_on(RATE, move || {
        rate.store(7, Ordering::Release);
        loads.fetch_add(1, Ordering::Relaxed);
    });
}
assert_eq!(exec.execute(tasks), [7, 14, 21]);
assert_eq!(loads.load(Ordering::Relaxed), 1); // needed by three tasks, loaded once

// Waiting for another task of the batch: name its place; outputs stay in task order
let total = &AtomicU64::new(0);
let mut tasks: Vec<_> = (0..3u64)
    .map(|i| After::new(move || total.fetch_add(i + 1, Ordering::AcqRel)))
    .collect();
tasks[0].wait_for(1);
tasks[0].wait_for(2);
assert_eq!(exec.execute(tasks), [5, 0, 2]);
```

The first 512 bytes of closures stay on the stack, and the list of entries is the very `Vec`
handed to the executor, so a typical split allocates once: ≈ 3.6 ns per task for a split of 8,
2.3 ns for large ones, against 11 – 14 ns with one `Box<dyn FnOnce>` per task (see Benchmarks).

Rules:
- Create one executor at the entry point and pass it down by reference. In a task, `execute` /
  `split` return once the subtasks are done.
- A batch handed over takes no more tasks, a running task no more dependencies: `split` again in
  the task for work found there.
- `depend_on(key, work)` brings the task that does the work; equal keys run once. A dependency has no
  output: it leaves its result where both sides can see it.
- `wait_for(place)` waits for a task of the same batch. A place the batch lacks and a cycle panic.
- To work out dependencies on demand, or skip work already done (`finished`), implement `Execute`.
- Dependencies are the executor's job; one that never calls `depend` ignores them.
  `run_in_order` is a ready one for a single thread.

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

## `switch!`: a closed set, dispatched by position

The macro writes a `match` out: arm `i` binds the closure's parameter to the `i`-th type's
vtable, a constant, so every call through it is direct and inlined. As fast as the hand-written
`match`, at 8 arms and at 100 (see Benchmarks).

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
    // opcode = position; any other opcode runs `Bad`
    switch!(op, InsnFns, [Add, Mul, Neg], Bad, |v| (v.exec)(acc, arg))
});
assert_eq!(acc, -17);
// without a default: `Option`, `None` past the end
assert_eq!(switch!(7u8, InsnFns, [Add, Mul, Neg], |v| (v.exec)(1, 1)), None);
```

## Jump table from a type list (run-time tables, tail calls)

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

For a closed set in a hot loop prefer `switch!`: a `JumpTable` call is indirect, so the handler is
not inlined (2.2× slower when the opcode is predictable). It is the tool when entries are set at
run time, and the vehicle for tail calls (`become` through `OPS.byte(op)`).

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

## How it gets fast: what the optimiser is made to do

Dispatch costs come from three things: a **call the compiler cannot see through** (no inlining,
arguments spilled, a call and a return), a **branch the CPU cannot predict** (≈ 5 – 6 ns on this
machine when an indirect target changes at random), and **memory** (allocations, buffers written
and read back). Each piece of the crate removes one of them; where it cannot, the tables below
say so.

### 1. Constant vtables become direct calls, then inlined code

`<V as FnSetOf<T>>::OF` is a `const`: the vtable for `T` is known at compile time. When code
reads a function pointer out of a **constant**, LLVM folds the load and the indirect call
becomes a direct call to `T`'s function, which it can then inline like any call:

```text
(<InsnFns as FnSetOf<Add>>::OF.exec)(vm, arg)   // load from a constant
  → call Add::exec(vm, arg)                     // folded to a direct call
  → the body of Add::exec, here                 // inlined, optimised with its caller
```

This only works where the vtable is a constant at the call site: in generic code
(`fn total<S: Shape>(..)`, monomorphised per type), in a `switch!` arm, in a batch function
(one per type). A vtable **read at run time** (`Obj`, `Thin`, `JumpTable::byte(op)`) is a real
indirect call: not inlined, ≈ the cost of `&dyn`. Fast paths are therefore built so that the
choice of type happens **once** (per type, per arm) and the per-item code sees constants.

### 2. `switch!`: the `match` written out, not discovered

A run-time index still has to pick a type. `switch!(op, V, [T0, T1, …], D, |v| body)` expands to

```text
match op {
    0 => { let v = <V as FnSetOf<T0>>::OF; body }
    1 => { let v = <V as FnSetOf<T1>>::OF; body }
    …
    _ => { let v = <V as FnSetOf<D>>::OF; body }
}
```

so each arm calls a constant (point 1) and the handlers are inlined into the arms: exactly the
code of a hand-written `match` on the opcode. What LLVM then does with the `match`:

| arms | what LLVM emits (AArch64, this toolchain) | cost |
|---|---|---|
| few (8 in `tests/dispatch.rs`) | a compare tree (binary search on the opcode) | a few compares; predicted if the opcode pattern is |
| many (100 in `tests/big.rs`) | a jump table: `adr; ldrsw; br` | one indirect branch, no call; handlers still inlined |

A jump table cannot be forced from Rust, and forcing it with
`-C llvm-args=-min-jump-table-entries=4` changed nothing measurable at 8 arms: both shapes are
one hard-to-predict branch per dispatch. What matters is that the handlers are **inlined**.

Two details the macro takes care of, both measured:

- The arms are **written out**. The previous `TypeList::dispatch` reached the same `match` by
  recursion (`if i == 0 { … } else { Tail::dispatch(i - 1, …) }`) and needed
  `#[inline(always)]` at every level (plain `#[inline]`: 13 % slower); even then the compare
  chain came out laid worse, 46 % slower than `match` on the fused program.
- A listed type that is also the default gets **only the `_` arm**. Two arms with identical
  bodies (`5 => Halt` and `_ => Halt`) made LLVM lay out the compares worse: 3.6 ms vs 2.4 ms.

### 3. When `switch!` is faster than a table of `fn` pointers, and when it is not

| opcode stream | `switch!` / `match` | `JumpTable` (indirect call) | why |
|---|---|---|---|
| predictable (cyclic, `tests/big.rs`) | **0.58 ns / op** | 1.27 ns / op | both branches predict; `switch!` inlines the handler, the table pays call + return + spills |
| random over 100 targets | 6.2 ns / op | **5.8 ns / op** | both mispredict almost every time; the misprediction (≈ 5 ns) dominates and inlining saves little |

So: a closed set in a hot loop → `switch!`; the set built at run time, or tail calls → `JumpTable`.
Nothing makes a random indirect branch cheap; reduce the number of dispatches instead (points 4
and 5).

### 4. Fewer dispatches: superinstructions and tail calls

- **Superinstructions** (a peephole pass in `tests/dispatch.rs`): `Push k; Dup; Mul; Add` →
  `PushSqAdd k`, `Push 3; Drop` → `PushDrop`. 3.6 – 4× fewer dispatches gives 3.7 – 4× less
  time: the gain is the fraction of dispatches removed.
- **Tail calls** (`become`, nightly): every handler ends with its own indirect jump to the next
  one, through the `JumpTable`. There is no central loop, and each jump site has its own
  history in the branch predictor (the "threaded code" effect), so transitions such as
  "`PushSqAdd` is followed by `PushDrop`" are learnt. Fastest way in the interpreter bench
  (2.20 ms vs 2.39 for `switch!`).

### 5. No dispatch per item: store by type

`Buckets` keeps each type's values in their own array. A `#[batch]` method is one indirect call
**per type**; inside, the loop is monomorphic, so `T::area` is inlined and the loop can be
unrolled and vectorised. 4 000 000 shapes: 14.8 ms for `match` per shuffled `enum`, 1.6 – 2.2 ms
by type.

- Results with a value come back **128 at a time** from a buffer on the stack
  (`ThisSlice::map_chunks`), handed to the caller's closure: the buffer stays in L1, the closure
  (behind `dyn`) is called once per chunk, not per value. Summing a chunk at a time also lets
  the compiler keep several partial sums: 1.63 ms, faster than the hand-written per-type loop
  (2.13 ms). Writing one result per value into an output slice, then summing it, was 2.72 ms
  (8 MB written and read back).
- Filling: `extend` looks the type's group up **once**, then it is a `Vec` extend (1.0 ms for 1M
  values, same as a plain `Vec`). One value at a time needs a `TypeId` lookup each (≈ 1.4 ns at
  the fourth group, 2.4 ms in all); without a global table it cannot be O(1), so that path was
  removed.

### 6. Allocations: `Split`

`Split` stores closures of any types without one `Box<dyn FnOnce>` each: the first 512 bytes go
into an array inside `Split` (on the stack), each entry is `(pointer, one fn pointer that runs
or drops the closure)`, and that entry `Vec` is the very one handed to the executor (offsets
turned into addresses in place). A split of 8 tasks allocates once instead of 3 – 9 times:
3.6 ns per task instead of 14.

### Pitfalls met on the way

- **Loop-index operands**: a handler computing `x * (2K + 1)` with `x` = the loop index let LLVM
  strength-reduce it into one induction variable per arm; with 100 arms they spilled to the
  stack (257 loads, 177 stores in the loop) and `match` ran 3 – 9× slower than the table.
  Interpreter operands come from memory; the bench reads them from memory.
- **`#[inline]` is a hint**: generic code across crates is inlined because it is monomorphised
  in the caller's crate; a recursion through traits needs `#[inline(always)]` at every level.
  Writing the code out (a macro) is more reliable than asking for inlining.
- **Measure the hot function, not the total**: under machine load the noise was ±5 %; every
  number above is the best of 7 runs, median of 3 rounds.

## Benchmarks

Only the fast ways are kept, each against a plain `match` / hand-written baseline; slower ones
(indirect call per item, `&dyn`, per-value `push`, results through a big buffer, recursive type
list dispatch) were measured, then removed from the crate.

### Environment

| | |
|---|---|
| machine | Apple M5 Max, 18 cores (6 performance + 12 efficiency), 128 GiB, macOS 26.6 |
| toolchain | `rustc 1.102.0-nightly (064405c5f 2026-12-02)`, `aarch64-apple-darwin` |
| build | `cargo test --release` (default release profile: `opt-level = 3`, no LTO, 16 codegen units) |
| code | functable 0.3.0 |
| load | load average ≈ 15 – 17 during the runs (other jobs on the machine): treat ±5 % as noise |

### Method

- Each way runs its whole workload 7 times in a row; the **best** of the 7 is reported (the
  least disturbed run). The whole bench was then run **3 times**; the tables list all three
  and their **median**, in milliseconds.
- The input goes through `std::hint::black_box`, so nothing is computed at compile time.
- Every way must produce the same result, asserted by the test; the small `*_agree` tests check
  the same on every `cargo test`.
- "speed" is median(baseline) / median(way): above 1× is faster than the baseline.

### 1. Interpreter (`tests/dispatch.rs`)

A stack machine with 6 instructions (`Push`, `Add`, `Mul`, `Dup`, `Drop`, `Halt`). The program is
`Push 1`, then 2 000 000 times `Push k; Dup; Mul; Add; Push 3; Drop` (k = i mod 7), then `Halt`:
**12 000 002 instructions**. The handlers are tiny, so the time is dispatch. "ns / item" divides
by the 12 000 002 original instructions, also for the fused programs.

```sh
cargo test --release --features nightly --test dispatch -- --ignored --nocapture
```

| way | what it measures | run 1 | run 2 | run 3 | median | ns / item | speed |
|---|---|--:|--:|--:|--:|--:|--:|
| `match` | Rust `match` on the opcode (baseline) | 9.67 | 9.99 | 8.96 | **9.67** | 0.81 | 1.00× |
| `switch` | `switch!` over the type list | 9.67 | 9.56 | 9.26 | **9.56** | 0.80 | 1.01× |
| `super+match` | program fused into superinstructions, run by `match` (baseline) | 2.54 | 2.60 | 2.65 | **2.60** | 0.22 | 3.72× |
| `super+switch` | fused, run by `switch!` | 2.39 | 2.37 | 2.47 | **2.39** | 0.20 | 4.05× |
| `super+tail` | fused, `become` from handler to handler through a `JumpTable` (nightly) | 2.13 | 2.20 | 2.27 | **2.20** | 0.18 | 4.40× |

- **`switch!` is a `match`**: the macro writes the arms out, each calling a constant vtable, so
  the code is what the hand-written `match` gives. The type-list recursion it replaces
  (`TypeList::dispatch`) was 46 % slower on the fused program: the same compares, laid out worse.
  A type that is both listed and the default goes to `_` alone; two identical arms cost the
  same 46 %.
- **Superinstructions** cut the dispatches: `Push k; Dup; Mul; Add` → `PushSqAdd k` and
  `Push 3; Drop` → `PushDrop`, 62 → 22 ops per 10 iterations (a favourable program).
- **Tail calls** (nightly) give each handler its own indirect jump to the next: the fastest.
- With 8 opcodes LLVM compiles the `match` to a compare tree, not a jump table; forcing one
  (`-C llvm-args=-min-jump-table-entries=4`) changed nothing measurable.

### 2. A table of 100 functions (`tests/big.rs`)

100 handlers `H<0>` … `H<99>` (different code each), 10 000 000 instructions, each with an operand
read from memory; opcodes random (unpredictable) or cyclic `0, 1, …, 99, 0, …` (predictable).

```sh
cargo test --release --test big -- --ignored --nocapture
```

| stream | way | run 1 | run 2 | run 3 | median | ns / op | speed |
|---|---|--:|--:|--:|--:|--:|--:|
| random | `match`, 100 arms (baseline) | 62.85 | 63.66 | 61.52 | **62.85** | 6.29 | 1.00× |
| random | `switch!` | 62.93 | 60.30 | 61.87 | **61.87** | 6.19 | 1.02× |
| random | `JumpTable` (indirect call) | 58.76 | 57.98 | 58.14 | **58.14** | 5.81 | 1.08× |
| cyclic | `match`, 100 arms (baseline) | 6.05 | 4.89 | 5.39 | **5.39** | 0.54 | 1.00× |
| cyclic | `switch!` | 5.81 | 5.82 | 5.91 | **5.82** | 0.58 | 0.93× |
| cyclic | `JumpTable` (indirect call) | 12.65 | 12.83 | 12.52 | **12.65** | 1.27 | 0.43× |

- At 100 arms LLVM builds the jump table itself: `match` and `switch!` compile to
  `adr; ldrsw; br`, `JumpTable` to a `blr` call.
- **Random**: every way pays one mispredicted indirect branch (≈ 6 ns); they are within 8 %.
- **Predictable**: `switch!` / `match` inline the handlers, 2.2× faster than calling through
  `fn` pointers. Use `switch!` for a closed set; `JumpTable` when the table is built at run time
  or for tail calls.
- Pitfall found on the way: with the loop index as operand, LLVM strength-reduced
  `x * (2K + 1)` into 100 induction variables spilled to the stack, and `match` / `switch!` ran
  3 – 9× slower than `JumpTable`. Real interpreters read operands from memory; the bench does.

### 3. Heterogeneous objects (`tests/objects.rs`)

Four shape types, 1 000 000 of each (**4 000 000 objects**); the bench sums their areas. `Shape`
is a `#[vtable]` trait with `#[batch] fn area`.

```sh
cargo test --release --test objects -- --ignored --nocapture
```

| way | what it measures | run 1 | run 2 | run 3 | median | ns / item | speed |
|---|---|--:|--:|--:|--:|--:|--:|
| `enum` | `Vec<enum>` shuffled, `match` per item (baseline) | 14.81 | 14.81 | 14.64 | **14.81** | 3.70 | 1.00× |
| `buckets` | hand-written: one `Vec<T>` per type, a loop each (reference) | 2.13 | 2.16 | 2.13 | **2.13** | 0.53 | 6.95× |
| `Buckets batch` | `Buckets` + generated `ShapeBatch::area`, results a chunk at a time | 1.70 | 1.63 | 1.57 | **1.63** | 0.41 | 9.09× |
| `Buckets slices` | `Buckets::slice::<T>()` per type into a generic `sum` | 2.27 | 2.16 | 2.13 | **2.16** | 0.54 | 6.86× |

- **Storing by type** removes the per-object indirect call: one monomorphic loop per type.
- **The batch call is the fastest**: its results come 128 at a time from a buffer on the stack
  (`ThisSlice::map_chunks`), and summing each chunk lets the compiler keep several partial sums.
  The earlier form, one result per value into an output slice, was 2.72 ms: 8 MB written and
  read back.
- Shuffled `Obj` / `&dyn` (≈ 4.7 ns per object, a mispredicted call each) and `Obj`s sorted by
  `type_key` (1.3 ns) were removed from the bench: store by type instead.

Filling, 1 000 000 values of the four types (`push_timing`):

| way | run 1 | run 2 | run 3 |
|---|--:|--:|--:|
| `Buckets::extend` per type | 0.97 | 1.17 | 1.11 |
| one `Vec<T>` per type by hand | 0.98 | 1.02 | 1.06 |

`extend` looks the group up once per call, then it is a `Vec` extend. Per-value `push` (a
`TypeId` lookup each, 2.4 ms) was removed.

### 4. `Split` (`tests/split.rs`)

Spawning and running tiny tasks on the calling thread (the arena alone, no threads), ns per task:

| tasks per split | run 1 | run 2 | run 3 | median |
|--:|--:|--:|--:|--:|
| 8 | 3.44 | 3.56 | 3.75 | **3.56** |
| 64 | 3.50 | 3.35 | 3.28 | **3.35** |
| 1 000 | 2.55 | 2.25 | 2.29 | **2.29** |
| 100 000 | 2.38 | 2.36 | 2.16 | **2.36** |

One `Box<dyn FnOnce>` per task, as `Split` used to store them, was 14.2 / 12.8 / 10.2 / 11.0 ns.

### 5. Three platforms: x86_64, aarch64, riscv64

Same code (functable 0.3.0), same benches, built for each target. Timing needs real hardware:
x86_64 and aarch64 were timed, riscv64 was only built and run under qemu (all tests pass; qemu
timings say nothing about hardware).

| | x86_64 | aarch64 | riscv64 |
|---|---|---|---|
| machine | Intel Core i5-14600K, Linux (Arch), glibc; pinned to a P-core (`taskset -c 2`), load ≈ 1 | Apple M5 Max, macOS 26.6, load ≈ 15 – 17 | none: `qemu-riscv64` (user mode) for correctness only |
| target | `x86_64-unknown-linux-gnu`, cross-built and linked against the machine's glibc | `aarch64-apple-darwin` (native) | `riscv64gc-unknown-linux-musl`, static |
| tests | all pass | all pass | all pass (including `become` tail calls) |

Medians of 3 rounds, best of 7 each, in ms (ns per task for `Split`):

| bench | way | x86_64 | aarch64 |
|---|---|--:|--:|
| interpreter (12M ops) | `match` | 13.51 | 9.67 |
| | `switch!` | 13.16 | 9.56 |
| | `super+match` | 4.11 | 2.60 |
| | `super+switch` | 4.12 | 2.39 |
| | `super+tail` (nightly) | 4.70 | 2.20 |
| 100 functions, random (10M ops) | `match` | 65.94 | 62.85 |
| | `switch!` | 68.26 | 61.87 |
| | `JumpTable` | 60.46 | 58.14 |
| 100 functions, cyclic (10M ops) | `match` | 13.37 | 5.39 |
| | `switch!` | 13.46 | 5.82 |
| | `JumpTable` | 13.00 | 12.65 |
| objects (4M) | `enum` per item | 20.49 | 14.81 |
| | hand-written buckets | 2.58 | 2.13 |
| | `Buckets` batch | 2.47 | 1.63 |
| | `Buckets` slices | 2.57 | 2.16 |
| filling (1M) | `Buckets::extend` | 0.65 | 1.11 |
| | `Vec` per type, `push` | 1.39 | ≈ 1.0 |
| `Split`, ns / task | 8 tasks | 5.22 | 3.56 |
| | 64 | 3.59 | 3.35 |
| | 1 000 | 2.53 | 2.29 |
| | 100 000 | 12.00 | 2.36 |

What LLVM emits on each (from `--emit=asm` of the same benches):

| | x86_64 | aarch64 | riscv64gc |
|---|---|---|---|
| `match` / `switch!`, 8 arms | jump table (`jmpq *`, `.LJTI`) | compare tree | jump table (`.LJTI`, `jr`) |
| `match` / `switch!`, 100 arms | jump table | jump table (`br`) | jump table |
| handlers in `match` / `switch!` | inlined (no call) | inlined | inlined |
| `JumpTable` | `call *` | `blr` | `jalr` |
| `#[batch]` area loop | SSE2 `mulpd` (2 × f64) | NEON `fmul v.2d` (2 × f64) | scalar `fmul.d`; with `-C target-feature=+v`, RVV `vfmul.vv` |

Where the platforms differ:

- **`switch!` = `match` everywhere**: same instruction count within one or two, same time within
  noise, on every target; the macro's code is the hand-written code.
- **x86_64 builds a jump table already at 8 arms**, aarch64 a compare tree; the interpreter is
  within noise either way: one indirect jump and a few compares cost about the same.
- **Predictable 100-target stream**: on the M5, `switch!` / `match` are 2.2× faster than the
  `fn` pointer table (inlining); on the i5-14600K all three take ≈ 7 cycles per op. The likely
  cause is that this core's indirect predictor does not fully learn one jump site cycling
  through 100 targets, so every way pays the same partial mispredictions and inlining no
  longer shows; no performance counters were available on that machine to confirm.
- **Tail calls**: fastest on aarch64, 14 % slower than `super+switch` on x86_64.
- **Random targets**: the `JumpTable` loop is the shortest code and is a few % ahead on both;
  the misprediction dominates.
- **Allocation is the platform's**: with musl's allocator (`x86_64-unknown-linux-musl`) a split
  of 1 000 tasks took 14.8 ns / task and `extend` 2.4 ms; with glibc 2.5 ns and 0.65 ms. glibc
  hands blocks above its mmap threshold straight to the kernel, so the 100 000-task split
  (≈ 3 MB of entries and closures per round) pays page faults: 12 ns / task, against 2.4 on
  macOS.
- **riscv64gc has no vector unit in its baseline**: the batch loop is scalar unless the target
  enables `v`.

To reproduce: `cargo test --release --features nightly --target <triple> --no-run`, copy the test
binaries to the machine, run each with `--ignored --nocapture --test-threads 1` (pinned to one
core where the CPU mixes core types).

### Choosing

| situation | use |
|---|---|
| logic over a trait, type known in some places and not in others | `#[vtable]` + generic functions: monomorphised where known, `Obj` where not |
| many objects of a few types | `Buckets` (`extend`), then `#[batch]` methods or typed slices |
| closed set of types picked by a tag / opcode | `switch!` |
| opcode stream, nightly available | superinstructions + tail calls through a `JumpTable` |
| open set / plugins, table built at run time | `JumpTable` / `FnTable` |

## `no_std`

The crate is `#![no_std]`. Without default features it needs neither `std` nor `alloc`: vtables,
handles, `switch!`, type lists, `JumpTable`, `Execute`. The `alloc` feature (default) adds
`Buckets`, `FnTable`, `Executor` and `Split`. CI builds both for `thumbv7em-none-eabihf`, a target
without `std`.

```toml
functable = { version = "0.3", default-features = false }                      # core only
functable = { version = "0.3", default-features = false, features = ["alloc"] } # + alloc
```

## Checks

`cargo test` (README examples are doctests), `cargo clippy --all-targets` (pedantic, no warnings),
`cargo +nightly miri test` (no UB in the unsafe parts). On every release tag CI also runs the
tests natively on aarch64 Linux and under qemu on riscv64, and builds for `thumbv7em-none-eabihf`
(no `std`), with and without `alloc`.
