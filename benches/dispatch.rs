//! One stack-machine interpreter, run by the crate's fast ways against a plain `match`:
//!
//! | way | how the next handler is reached |
//! |---|---|
//! | `match` | Rust `match` on the opcode (the baseline) |
//! | `switch` | [`switch!`]: the type list written out as a `match`, every handler a constant, inlined |
//! | `super+*` | the program first fused into superinstructions, then run by `match` / `switch` |
//! | `super+tail` | fused, and every handler jumps straight to the next one with `become` through a [`JumpTable`](functable::JumpTable) (feature `nightly`) |
//!
//! The ways must agree; how long each takes:
//! `cargo bench --features nightly --bench dispatch`.

#![cfg_attr(feature = "nightly", feature(explicit_tail_calls))]
#![cfg_attr(feature = "nightly", allow(incomplete_features))]

use std::hint::black_box;
use std::time::Instant;

use functable::{FnSet, switch};

struct Vm {
    stack: Vec<i64>,
    pc: usize,
}

/// One instruction kind: its behaviour, written once.
trait Insn {
    fn exec(vm: &mut Vm, arg: i64);
}

struct Push;
struct Add;
struct Mul;
struct Dup;
struct Drop;
struct Halt;
/// Superinstruction: `Push k; Dup; Mul; Add`.
struct PushSqAdd;
/// Superinstruction: `Push k; Drop` (leaves the stack as it was).
struct PushDrop;

fn mul16(a: i64, b: i64) -> i64 {
    a.wrapping_mul(b) & 0xffff
}

impl Insn for Push {
    fn exec(vm: &mut Vm, arg: i64) {
        vm.stack.push(arg);
    }
}
impl Insn for Add {
    fn exec(vm: &mut Vm, _: i64) {
        let b = vm.stack.pop().unwrap();
        let a = vm.stack.last_mut().unwrap();
        *a = a.wrapping_add(b);
    }
}
impl Insn for Mul {
    fn exec(vm: &mut Vm, _: i64) {
        let b = vm.stack.pop().unwrap();
        let a = vm.stack.last_mut().unwrap();
        *a = mul16(*a, b);
    }
}
impl Insn for Dup {
    fn exec(vm: &mut Vm, _: i64) {
        vm.stack.push(*vm.stack.last().unwrap());
    }
}
impl Insn for Drop {
    fn exec(vm: &mut Vm, _: i64) {
        vm.stack.pop();
    }
}
impl Insn for Halt {
    fn exec(vm: &mut Vm, _: i64) {
        vm.pc = usize::MAX;
    }
}
impl Insn for PushSqAdd {
    fn exec(vm: &mut Vm, k: i64) {
        let a = vm.stack.last_mut().unwrap();
        *a = a.wrapping_add(mul16(k, k));
    }
}
impl Insn for PushDrop {
    fn exec(_: &mut Vm, _: i64) {}
}

/// The vtable: here a single function, but any number of fields works the same way.
#[derive(Clone, Copy, FnSet)]
#[fnset(Insn)]
struct InsnFns {
    exec: fn(&mut Vm, i64),
}

/// Opcode = position in this list (the `JumpTable` of the tail-call way).
#[cfg(feature = "nightly")]
type Isa = functable::types![Push, Add, Mul, Dup, Drop, Halt, PushSqAdd, PushDrop];
const PUSH: u8 = 0;
const ADD: u8 = 1;
const MUL: u8 = 2;
const DUP: u8 = 3;
const DROP: u8 = 4;
const HALT: u8 = 5;
const PUSH_SQ_ADD: u8 = 6;
const PUSH_DROP: u8 = 7;

fn program(n: usize) -> Vec<(u8, i64)> {
    let mut p = vec![(PUSH, 1)];
    for i in 0..n {
        let k = i64::try_from(i % 7).unwrap();
        p.extend([(PUSH, k), (DUP, 0), (MUL, 0), (ADD, 0), (PUSH, 3), (DROP, 0)]);
    }
    p.push((HALT, 0));
    p
}

/// Peephole pass: fuse the two frequent sequences into superinstructions.
fn fuse(code: &[(u8, i64)]) -> Vec<(u8, i64)> {
    let mut out = Vec::with_capacity(code.len());
    let mut i = 0;
    while i < code.len() {
        let ops: Vec<u8> = code[i..code.len().min(i + 4)].iter().map(|c| c.0).collect();
        if ops.starts_with(&[PUSH, DUP, MUL, ADD]) {
            out.push((PUSH_SQ_ADD, code[i].1));
            i += 4;
        } else if ops.starts_with(&[PUSH, DROP]) {
            out.push((PUSH_DROP, 0));
            i += 2;
        } else {
            out.push(code[i]);
            i += 1;
        }
    }
    out
}

fn run_match(code: &[(u8, i64)], vm: &mut Vm) {
    while let Some(&(op, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        match op {
            PUSH => <Push as Insn>::exec(vm, arg),
            ADD => <Add as Insn>::exec(vm, arg),
            MUL => <Mul as Insn>::exec(vm, arg),
            DUP => <Dup as Insn>::exec(vm, arg),
            DROP => <Drop as Insn>::exec(vm, arg),
            PUSH_SQ_ADD => <PushSqAdd as Insn>::exec(vm, arg),
            PUSH_DROP => <PushDrop as Insn>::exec(vm, arg),
            _ => <Halt as Insn>::exec(vm, arg),
        }
    }
}

/// The type list written out as a `match` by [`switch!`]: every handler a constant, so inlined.
fn run_switch(code: &[(u8, i64)], vm: &mut Vm) {
    while let Some(&(op, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        switch!(op, InsnFns, [Push, Add, Mul, Dup, Drop, Halt, PushSqAdd, PushDrop], Halt, |v| (v.exec)(vm, arg));
    }
}

#[cfg(feature = "nightly")]
#[path = "dispatch/tail.rs"]
mod tail;

fn run_with<C: ?Sized>(code: &C, run: impl Fn(&C, &mut Vm)) -> i64 {
    let mut vm = Vm { stack: Vec::with_capacity(64), pc: 0 };
    run(black_box(code), &mut vm);
    vm.stack[0]
}

fn time(name: &str, run: &dyn Fn() -> i64) -> i64 {
    let mut best = u128::MAX;
    let mut out = 0;
    for _ in 0..7 {
        let t = Instant::now();
        out = run();
        best = best.min(t.elapsed().as_micros());
    }
    println!("{name:<14} {best:>8} µs   result {out}");
    out
}

/// Runs `program(n)` every way through `each(name, runner)`; returns every result.
fn all_ways(n: usize, each: &dyn Fn(&str, &dyn Fn() -> i64) -> i64) -> Vec<i64> {
    let code = program(n);
    let fused = fuse(&code);

    #[allow(unused_mut)]
    let mut out = vec![
        each("match", &|| run_with(code.as_slice(), run_match)),
        each("switch", &|| run_with(code.as_slice(), run_switch)),
        each("super+match", &|| run_with(fused.as_slice(), run_match)),
        each("super+switch", &|| run_with(fused.as_slice(), run_switch)),
    ];
    #[cfg(feature = "nightly")]
    {
        out.push(each("super+tail", &|| run_with(fused.as_slice(), tail::run)));
    }
    out
}

fn dispatch_ways_agree() {
    let r = all_ways(1_000, &|_, run| run());
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}

fn fusion_shrinks_program() {
    let code = program(10);
    assert_eq!((code.len(), fuse(&code).len()), (62, 22));
}

fn dispatch_timing() {
    let r = all_ways(2_000_000, &time);
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}

/// `cargo bench` times; `cargo test` only checks.
fn main() {
    if std::env::args().any(|a| a == "--bench") {
        dispatch_timing();
    } else {
        dispatch_ways_agree();
        fusion_shrinks_program();
    }
}
