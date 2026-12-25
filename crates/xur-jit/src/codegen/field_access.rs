//! Loads and stores through a pointer (see [`crate::field_access`]).

use cranelift::codegen::ir::MemFlagsData;
use cranelift::prelude::*;

use super::InnerCtx;
use crate::abi::Helper;
use crate::analysis::NativeTy;
use crate::field_access::{AccessKind, FieldAccess};

/// Emits `access`, leaving the builder where the instructions it stands for
/// go: they run when it can't be made. Gives the block both ways lead to.
pub(super) fn emit_field_access(
    b: &mut FunctionBuilder,
    ctx: InnerCtx<'_>,
    vars: &[Variable],
    access: &FieldAccess,
) -> Block {
    let direct = b.create_block();
    let by_vm = b.create_block();
    let done = b.create_block();
    b.set_cold_block(by_vm);

    let value = b.use_var(vars[access.pointer.0 as usize]);
    let pointee = b.ins().iconst(types::I32, i64::from(access.pointee));
    let call = b
        .ins()
        .call(ctx.helper(Helper::PointerTo), &[value, pointee]);
    let address = b.inst_results(call)[0];
    // Zero (null, or not such a pointer), or so high that the field would be
    // past the end of memory: one comparison, as zero less one is the highest
    // address of all.
    let end = u64::from(access.offset) + u64::from(access.ty.byte_width());
    let below = b.ins().iadd_imm_s(address, -1);
    let limit = b.ins().iconst(types::I64, (u64::MAX - end) as i64);
    let in_memory = b.ins().icmp(IntCC::UnsignedLessThan, below, limit);
    b.ins().brif(in_memory, direct, &[], by_vm, &[]);

    b.switch_to_block(direct);
    // The address may be unaligned, or not there at all, and other threads
    // and native code use the memory: every access is made, once.
    let memory = MemFlagsData::new().with_volatile(true);
    let offset = access.offset as i32;
    let in_memory_ty = if access.ty == NativeTy::Bool {
        types::I8
    } else {
        access.ty.clif()
    };
    match access.kind {
        AccessKind::Load(dst) => {
            let mut loaded = b.ins().load(in_memory_ty, memory, address, offset);
            if access.ty == NativeTy::Bool {
                let set = b.ins().icmp_imm_u(IntCC::NotEqual, loaded, 0);
                loaded = b.ins().uextend(types::I64, set);
            }
            b.def_var(vars[dst.0 as usize], loaded);
            b.ins().jump(done, &[]);
        }
        AccessKind::Store(_) | AccessKind::StoreInt(_) => {
            let new = match access.kind {
                AccessKind::StoreInt(literal) => b.ins().iconst(
                    in_memory_ty,
                    // A constant's bits above its type's width must be clear.
                    literal & (u64::MAX >> (64 - in_memory_ty.bits())) as i64,
                ),
                AccessKind::Store(from) | AccessKind::Load(from) => {
                    let held = b.use_var(vars[from.0 as usize]);
                    match (ctx.ty(from), access.ty) {
                        (NativeTy::F64, NativeTy::F32) => b.ins().fdemote(types::F32, held),
                        (NativeTy::F32, NativeTy::F64) => b.ins().fpromote(types::F64, held),
                        (NativeTy::Bool, NativeTy::Bool) => b.ins().ireduce(types::I8, held),
                        _ => held,
                    }
                }
            };
            // A field that holds the value already isn't written, as when the
            // VM does it.
            let bits = Type::int(in_memory_ty.bits() as u16).unwrap_or(in_memory_ty);
            let new_bits = if in_memory_ty.is_float() {
                b.ins().bitcast(bits, MemFlagsData::new(), new)
            } else {
                new
            };
            let old_bits = b.ins().load(bits, memory, address, offset);
            let differs = b.ins().icmp(IntCC::NotEqual, old_bits, new_bits);
            let write = b.create_block();
            b.ins().brif(differs, write, &[], done, &[]);
            b.switch_to_block(write);
            b.ins().store(memory, new_bits, address, offset);
            b.ins().jump(done, &[]);
        }
    }
    b.switch_to_block(by_vm);
    done
}
