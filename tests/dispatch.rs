//! One stack-machine interpreter, dispatched every way the crate allows, plus the three
//! interpreter techniques built on it:
//!
//! | way | how the next handler is reached |
//! |---|---|
//! | `match` | Rust `match` on the opcode (the baseline) |
//! | `jump` | [`JumpTable`] of vtables, indirect call from a central loop |
//! | `threaded` | program pre-decoded to function pointers, indirect call from a loop |
//! | `dyn` | `&dyn Trait` per instruction |
//! | `thin` | one-word [`Thin`] handle per instruction |
//! | `typelist` | [`TypeList::dispatch`]: the type list unrolled into a `match`, handlers inlined |
//! | `tail` | every handler jumps straight to the next one with `become` (feature `nightly`) |
//! | `super+*` | the program first fused into superinstructions, then run by `match` / `jump` |
//!
//! The ways must agree; `dispatch_timing` (ignored by default) prints how long each takes:
//! `cargo test --release --features nightly --test dispatch -- --ignored --nocapture`.

#![cfg_attr(feature = "nightly", feature(explicit_tail_calls))]
#![cfg_attr(feature = "nightly", allow(incomplete_features))]

use std::hint::black_box;
use std::time::Instant;

use functable::{FnSet, FnSetOf, JumpTable, Thin, This, TypeList, TypeRow, Virtual};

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

/// Opcode = position in this list.
type Isa = functable::types![Push, Add, Mul, Dup, Drop, Halt, PushSqAdd, PushDrop];
const PUSH: u8 = 0;
const ADD: u8 = 1;
const MUL: u8 = 2;
const DUP: u8 = 3;
const DROP: u8 = 4;
const HALT: u8 = 5;
const PUSH_SQ_ADD: u8 = 6;
const PUSH_DROP: u8 = 7;

const OPS: JumpTable<InsnFns, 256> =
    JumpTable::from_row(<Isa as TypeRow<InsnFns, 256>>::ROW, <InsnFns as FnSetOf<Halt>>::OF);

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

fn run_jump(code: &[(u8, i64)], vm: &mut Vm) {
    while let Some(&(op, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        (OPS.byte(op).exec)(vm, arg);
    }
}

/// Scheme 1: the type list unrolled into a `match`, every handler a constant, so inlined.
fn run_typelist(code: &[(u8, i64)], vm: &mut Vm) {
    while let Some(&(op, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        if Isa::dispatch(usize::from(op), |v: InsnFns| (v.exec)(vm, arg)).is_none() {
            <Halt as Insn>::exec(vm, arg);
        }
    }
}

/// Pre-decoded: the program already holds function pointers ("direct threading").
fn run_threaded(code: &[(InsnFns, i64)], vm: &mut Vm) {
    while let Some(&(f, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        (f.exec)(vm, arg);
    }
}

trait DynInsn {
    fn exec(&self, vm: &mut Vm, arg: i64);
}
impl<T: Insn> DynInsn for T {
    fn exec(&self, vm: &mut Vm, arg: i64) {
        T::exec(vm, arg);
    }
}

fn run_dyn(code: &[(&dyn DynInsn, i64)], vm: &mut Vm) {
    while let Some(&(f, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        f.exec(vm, arg);
    }
}

/// Object-style: each instruction is a value carrying its own vptr; the program holds one-word
/// handles to them.
#[derive(Clone, Copy)]
struct ObjFns {
    exec: fn(This<'_>, &mut Vm),
}
impl FnSet for ObjFns {
    type Threads = functable::Local;
}
struct WithArg<T>(i64, core::marker::PhantomData<T>);
impl<T: Insn> FnSetOf<WithArg<T>> for ObjFns {
    // SAFETY: only paired with a `WithArg<T>`.
    const VTABLE: &'static Self = &ObjFns {
        exec: |this, vm| T::exec(vm, unsafe { this.cast::<WithArg<T>>() }.0),
    };
}

fn run_thin(code: &[Thin<'_, ObjFns>], vm: &mut Vm) {
    while let Some(&h) = code.get(vm.pc) {
        vm.pc += 1;
        let (v, this) = h.parts();
        (v.exec)(this, vm);
    }
}

/// Scheme 2: no central loop. Each handler runs its instruction, then looks up the next one
/// and `become`s it: a guaranteed tail call, so the stack does not grow, and every handler has
/// its own indirect jump, which the branch predictor learns per predecessor.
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
    let threaded: Vec<(InsnFns, i64)> = code.iter().map(|&(op, arg)| (*OPS.byte(op), arg)).collect();

    let objs: [&dyn DynInsn; 6] = [&Push, &Add, &Mul, &Dup, &Drop, &Halt];
    let dyn_code: Vec<(&dyn DynInsn, i64)> =
        code.iter().map(|&(op, arg)| (objs[usize::from(op)], arg)).collect();

    // Each `Virtual` owns its argument; build them per opcode kind, then hand out handles.
    let pushes: Vec<Virtual<'_, ObjFns, WithArg<Push>>> = code
        .iter()
        .map(|&(_, arg)| Virtual::new(WithArg(arg, core::marker::PhantomData)))
        .collect();
    let add = Virtual::<ObjFns, _>::new(WithArg::<Add>(0, core::marker::PhantomData));
    let mul = Virtual::<ObjFns, _>::new(WithArg::<Mul>(0, core::marker::PhantomData));
    let dup = Virtual::<ObjFns, _>::new(WithArg::<Dup>(0, core::marker::PhantomData));
    let drop = Virtual::<ObjFns, _>::new(WithArg::<Drop>(0, core::marker::PhantomData));
    let halt = Virtual::<ObjFns, _>::new(WithArg::<Halt>(0, core::marker::PhantomData));
    let thin_code: Vec<Thin<'_, ObjFns>> = code
        .iter()
        .enumerate()
        .map(|(i, &(op, _))| match op {
            PUSH => pushes[i].thin(),
            ADD => add.thin(),
            MUL => mul.thin(),
            DUP => dup.thin(),
            DROP => drop.thin(),
            _ => halt.thin(),
        })
        .collect();

    #[allow(unused_mut)]
    let mut out = vec![
        each("match", &|| run_with(code.as_slice(), run_match)),
        each("jump", &|| run_with(code.as_slice(), run_jump)),
        each("threaded", &|| run_with(threaded.as_slice(), run_threaded)),
        each("dyn", &|| run_with(dyn_code.as_slice(), run_dyn)),
        each("thin", &|| run_with(thin_code.as_slice(), run_thin)),
        each("typelist", &|| run_with(code.as_slice(), run_typelist)),
        each("super+match", &|| run_with(fused.as_slice(), run_match)),
        each("super+jump", &|| run_with(fused.as_slice(), run_jump)),
        each("super+typelist", &|| run_with(fused.as_slice(), run_typelist)),
    ];
    #[cfg(feature = "nightly")]
    {
        out.push(each("tail", &|| run_with(code.as_slice(), tail::run)));
        out.push(each("super+tail", &|| run_with(fused.as_slice(), tail::run)));
    }
    out
}

#[test]
fn dispatch_ways_agree() {
    let r = all_ways(1_000, &|_, run| run());
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}

#[test]
fn fusion_shrinks_program() {
    let code = program(10);
    assert_eq!((code.len(), fuse(&code).len()), (62, 22));
}

#[test]
#[ignore = "timing; run with --release --features nightly -- --ignored --nocapture"]
fn dispatch_timing() {
    let r = all_ways(2_000_000, &time);
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}
