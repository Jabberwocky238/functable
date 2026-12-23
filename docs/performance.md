# functable: how it gets fast, and the benchmarks

[中文](performance.zh-CN.md) · [README](../README.md)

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

### 6. Tasks: one table, no locks

An executor has one table of tasks, in blocks of 64. An entry is 64 bytes, a cache line of its own:

| bytes | |
|---|---|
| 0 – 7 | state: done, failed, how many tasks it waits for, who waits for it |
| 8 – 15 | the function that runs it: a one-function `FnSet`, by value |
| 16 – 63 | the closure itself, up to 48 bytes, else a box of it |

- **Adding a task allocates nothing** if its closure fits: it is written straight into the entry,
  and run there. Blocks stay with the executor and serve one scope after the other.
- **Finding work is a bitmap**: a block has a word with a bit for each task that may run. Offering
  a task sets its bit, taking it clears the bit; whoever cleared it has it.
- **One shared counter per add**: tasks added. Threads count what they finished once per block they
  worked through, and the scope is over when both numbers agree.
- **Waiting is a list through the table**: each task has a link of its own for the first task it
  waits for. Finishing a task walks its list and counts down. One of those that become free runs
  at once on the same thread, so a chain never changes threads.
- **One signal at a time**: whoever offers a task wakes a thread only if one sleeps and none is on
  its way. Whoever goes to sleep announces it, then looks once more; no fences besides the atomic
  operations that are needed anyway.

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

### 4. Tasks (`tests/parallel.rs`)

functable 0.4.0; best of 5, median of the runs. The Xeon is a Platinum 8269CY (2.5 GHz, Linux), a
shared machine, with the threads kept on one of its two sockets: across sockets the times double
at random. Its numbers are good to about 10 %.

Empty tasks, ns per task, by tasks per scope. This is the price of a task and of a scope:

| | 1 | 8 | 64 | 1 000 |
|---|--:|--:|--:|--:|
| M5 Max, 1 thread | 14.8 | 5.7 | 4.6 | 4.8 |
| 4 | 35.4 | 16.4 | 18.3 | 25.3 |
| 16 | 37.1 | 17.1 | 17.8 | 28.2 |
| Xeon, 1 thread | 133 | 43 | 32 | 36 |
| 4 | 255 | 81 | 102 | 63 |
| 16 | 252 | 94 | 111 | 87 |

30 000 empty tasks in a scope, ns per task, by the size of the closure. Above 48 bytes it is boxed;
with several threads one allocates and another frees, which is most likely what costs:

| | 8 B | 24 B | 48 B | 64 B | 256 B |
|---|--:|--:|--:|--:|--:|
| M5 Max, 1 thread | 5.7 | 5.9 | 6.1 | 22.6 | 23.1 |
| 8 | 9.2 | 8.9 | 8.7 | 105 | 105 |
| Xeon, 1 thread | 47 | 46 | 42 | 93 | 210 |
| 4 | 39 | 46 | 42 | 340 | 746 |
| 16 | 63 | 52 | 59 | 345 | 860 |

30 000 tasks of about 0.45 µs, ns per task (M5 Max), by threads:

|  | 1 | 2 | 4 | 8 | 16 |
|---|--:|--:|--:|--:|--:|
| independent | 455 | 270 | 134 | 85 | 62 |
| a tree: each waits for its parent | 484 | 281 | 142 | 90 | 65 |
| layers of 100 | 489 | 260 | 133 | 83 | 61 |
| a chain | 482 | 465 | 464 | 465 | 464 |

`ExecBatch` is worth it for independent tasks added by a thread others wait for. With dependencies
inside, tasks added one by one are faster (a tree on 16 threads: 65 ns against 80), as they start
while the rest is still being added.

### 5. Three platforms: x86_64, aarch64, riscv64

Same code (functable 0.3.0), same benches, built for each target. Timing needs real hardware:
x86_64 and aarch64 were timed, riscv64 was only built and run under qemu (all tests pass; qemu
timings say nothing about hardware).

| | x86_64 | aarch64 | riscv64 |
|---|---|---|---|
| machine | Intel Core i5-14600K, Linux (Arch), glibc; pinned to a P-core (`taskset -c 2`), load ≈ 1 | Apple M5 Max, macOS 26.6, load ≈ 15 – 17 | none: `qemu-riscv64` (user mode) for correctness only |
| target | `x86_64-unknown-linux-gnu`, cross-built and linked against the machine's glibc | `aarch64-apple-darwin` (native) | `riscv64gc-unknown-linux-musl`, static |
| tests | all pass | all pass | all pass (including `become` tail calls) |

Medians of 3 rounds, best of 7 each, in ms:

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
- **Allocation is the platform's**: with musl's allocator (`x86_64-unknown-linux-musl`) `extend`
  took 2.4 ms, with glibc 0.65 ms.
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
