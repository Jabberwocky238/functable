//! A tiny stack-machine interpreter dispatched four ways: `match`, a [`JumpTable`] of vtables
//! built from a type list, `&dyn Trait`, and [`Thin`] one-word handles.
//!
//! The ways must agree; `dispatch_timing` (ignored by default) prints how long each takes:
//! `cargo test --release --test dispatch -- --ignored --nocapture`.

use std::hint::black_box;
use std::time::Instant;

use functable::{FnSet, FnSetOf, JumpTable, Thin, This, TypeRow, Virtual};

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
        *a = a.wrapping_mul(b) & 0xffff;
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

/// The vtable: here a single function, but any number of fields works the same way.
#[derive(Clone, Copy)]
struct InsnFns {
    exec: fn(&mut Vm, i64),
}
impl FnSet for InsnFns {}
impl<T: Insn> FnSetOf<T> for InsnFns {
    const VTABLE: &'static Self = &InsnFns { exec: T::exec };
}

/// Opcode = position in this list.
type Isa = functable::types![Push, Add, Mul, Dup, Drop, Halt];

const OPS: JumpTable<InsnFns, 256> =
    JumpTable::from_row(<Isa as TypeRow<InsnFns, 256>>::ROW, <InsnFns as FnSetOf<Halt>>::OF);

fn program(n: usize) -> Vec<(u8, i64)> {
    let mut p = vec![(0, 1)];
    for i in 0..n {
        let k = i64::try_from(i % 7).unwrap();
        p.extend([(0, k), (3, 0), (2, 0), (1, 0), (0, 3), (4, 0)]);
    }
    p.push((5, 0));
    p
}

fn run_match(code: &[(u8, i64)], vm: &mut Vm) {
    while let Some(&(op, arg)) = code.get(vm.pc) {
        vm.pc += 1;
        match op {
            0 => <Push as Insn>::exec(vm, arg),
            1 => <Add as Insn>::exec(vm, arg),
            2 => <Mul as Insn>::exec(vm, arg),
            3 => <Dup as Insn>::exec(vm, arg),
            4 => <Drop as Insn>::exec(vm, arg),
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
impl FnSet for ObjFns {}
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

fn run_with<C: ?Sized>(code: &C, run: impl Fn(&C, &mut Vm)) -> i64 {
    let mut vm = Vm { stack: Vec::with_capacity(64), pc: 0 };
    run(black_box(code), &mut vm);
    vm.stack[0]
}

fn time(name: &str, run: &dyn Fn() -> i64) -> i64 {
    let mut best = u128::MAX;
    let mut out = 0;
    for _ in 0..5 {
        let t = Instant::now();
        out = run();
        best = best.min(t.elapsed().as_micros());
    }
    println!("{name:<10} {best:>8} µs   result {out}");
    out
}

/// Runs `program(n)` every way through `each(name, code, runner)`; returns the five results.
fn all_ways(n: usize, each: &dyn Fn(&str, &dyn Fn() -> i64) -> i64) -> [i64; 5] {
    let code = program(n);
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
            0 => pushes[i].thin(),
            1 => add.thin(),
            2 => mul.thin(),
            3 => dup.thin(),
            4 => drop.thin(),
            _ => halt.thin(),
        })
        .collect();

    [
        each("match", &|| run_with(code.as_slice(), run_match)),
        each("jump", &|| run_with(code.as_slice(), run_jump)),
        each("threaded", &|| run_with(threaded.as_slice(), run_threaded)),
        each("dyn", &|| run_with(dyn_code.as_slice(), run_dyn)),
        each("thin", &|| run_with(thin_code.as_slice(), run_thin)),
    ]
}

#[test]
fn dispatch_ways_agree() {
    let r = all_ways(1_000, &|_, run| run());
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}

#[test]
#[ignore = "timing; run with --release -- --ignored --nocapture"]
fn dispatch_timing() {
    let r = all_ways(2_000_000, &time);
    assert!(r.iter().all(|&x| x == r[0]), "{r:?}");
}
