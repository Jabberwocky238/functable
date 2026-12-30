//! Scheme 2 of `benches/dispatch.rs`: guaranteed tail calls. A separate file so stable
//! toolchains never parse `become`.

use super::{Halt, Insn, Isa, Vm};
use functable::{FnSet, FnSetOf, JumpTable, TypeRow};

type Step = fn(&mut Vm, &[(u8, i64)], usize);

#[derive(Clone, Copy)]
pub(super) struct TailFns {
    step: Step,
}
impl FnSet for TailFns {
    type Threads = functable::Local;
}
impl<T: Insn> FnSetOf<T> for TailFns {
    const VTABLE: &'static Self = &TailFns { step: step::<T> };
}

const STEPS: JumpTable<TailFns, 256> =
    JumpTable::from_row(<Isa as TypeRow<TailFns, 256>>::ROW, <TailFns as FnSetOf<Halt>>::OF);

fn step<T: Insn>(vm: &mut Vm, code: &[(u8, i64)], pc: usize) {
    T::exec(vm, code[pc].1);
    become next(vm, code, pc + 1)
}

fn next(vm: &mut Vm, code: &[(u8, i64)], pc: usize) {
    if vm.pc == usize::MAX {
        return;
    }
    if let Some(&(op, _)) = code.get(pc) {
        let f = STEPS.byte(op).step;
        become f(vm, code, pc)
    }
}

pub(super) fn run(code: &[(u8, i64)], vm: &mut Vm) {
    next(vm, code, 0);
}
