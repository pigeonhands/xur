//! The wrapper entry the VM calls: loads the frame's registers, calls the inner function, boxes its result.

use super::*;

/// Builds the uniform wrapper (`fn(interp, frame, out)`, the [`crate::JitEntry`]
/// ABI) that loads parameters from the call frame, invokes `inner_id`, and boxes
/// the result (or leaves the error in `out`). Defines it under `wrapper_id`.
pub(crate) fn build_wrapper(
    inner_id: FuncId,
    wrapper_id: FuncId,
    analysis: &Analysis,
    param_types: &[*const RtType],
    ctx: &mut cranelift::codegen::Context,
    builder_ctx: &mut FunctionBuilderContext,
    module: &mut JITModule,
) -> Result<(), JitError> {
    let ptr = module.target_config().pointer_type();
    let param_tys = &analysis.params;
    let ret_ty = analysis.ret;

    let mut sig = module.make_signature();
    sig.params.push(AbiParam::new(ptr)); // interp
    sig.params.push(AbiParam::new(ptr)); // frame
    sig.params.push(AbiParam::new(ptr)); // out

    ctx.func.signature = sig;
    ctx.func.name = symbol_name(module, wrapper_id);

    {
        let mut b = FunctionBuilder::new(&mut ctx.func, builder_ctx);
        let helpers = HelperRefs::declare(module, b.func)?;
        let reg_i64_ref = helpers.get(Helper::RegI64);
        let reg_f64_ref = helpers.get(Helper::RegF64);
        let ret_int_ref = helpers.get(Helper::ReturnInt);
        let ret_float_ref = helpers.get(Helper::ReturnFloat);
        let ret_f32_ref = helpers.get(Helper::ReturnF32);
        let inner_ref = module.declare_func_in_func(inner_id, b.func);

        let entry = b.create_block();
        b.switch_to_block(entry);
        b.append_block_params_for_function_params(entry);
        let interp = b.block_params(entry)[0];
        let frame = b.block_params(entry)[1];
        let out = b.block_params(entry)[2];

        // Run each parameter's check on the frame, as the interpreter does on
        // entry (retyping an int, coercing a record); a failure returns its
        // error, already written to `out`.
        for &(reg, ty, span) in &analysis.param_checks.entry {
            let reg_v = b.ins().iconst(types::I32, reg as i64);
            let ty_v = b.ins().iconst(ptr, param_types[ty] as i64);
            let call = b.ins().call(
                helpers.get(Helper::CheckParam),
                &[interp, frame, reg_v, ty_v, out],
            );
            let ok = b.inst_results(call)[0];
            let checked = b.create_block();
            let failed = b.create_block();
            b.ins().brif(ok, checked, &[], failed, &[]);
            b.switch_to_block(failed);
            // The error is the parameter's own check's, as when interpreted.
            let start = b.ins().iconst(types::I64, span.start as i64);
            let end = b.ins().iconst(types::I64, span.end as i64);
            b.ins()
                .call(helpers.get(Helper::ErrorAt), &[out, start, end]);
            b.ins().return_(&[]);
            b.switch_to_block(checked);
        }

        // The inner function's err_out is this wrapper's out slot. Read each
        // parameter from the frame and narrow it to the parameter's width (the
        // readers return a full i64 / f64).
        let mut args = vec![interp, out];
        for (i, pty) in param_tys.iter().enumerate() {
            let idx = b.ins().iconst(types::I32, i as i64);
            let arg = if pty.is_heap() {
                // A borrowed `*const Value` into the live frame (B1 never owns a
                // heap value natively).
                let call = b
                    .ins()
                    .call(helpers.get(Helper::RegValuePtr), &[frame, idx]);
                b.inst_results(call)[0]
            } else if pty.is_float() {
                let call = b.ins().call(reg_f64_ref, &[frame, idx]);
                let f = b.inst_results(call)[0];
                if *pty == NativeTy::F32 {
                    b.ins().fdemote(types::F32, f)
                } else {
                    f
                }
            } else {
                let call = b.ins().call(reg_i64_ref, &[frame, idx]);
                let raw = b.inst_results(call)[0];
                if pty.bits() < 64 {
                    b.ins().ireduce(pty.clif(), raw)
                } else {
                    raw
                }
            };
            args.push(arg);
        }
        // A closure that assigns its captures stores them back into this frame.
        if !analysis.assigned_captures.is_empty() {
            args.push(frame);
        }
        let call = b.ins().call(inner_ref, &args);
        let ok = b.inst_results(call)[0];
        let value = b.inst_results(call)[1];

        let ok_block = b.create_block();
        let err_block = b.create_block();
        b.ins().brif(ok, ok_block, &[], err_block, &[]);

        // Box the inner result: an f64 directly, or an integer extended to i64
        // (per its signedness) with its byte width + signedness for `IntValue`.
        b.switch_to_block(ok_block);
        if ret_ty.is_heap() {
            // A heap return: the inner already wrote the cloned `Value` into the
            // result slot (which is this wrapper's `out`), so there is nothing
            // to box here.
        } else if ret_ty == NativeTy::Bool {
            b.ins().call(helpers.get(Helper::ReturnBool), &[out, value]);
        } else if ret_ty == NativeTy::Unit {
            b.ins().call(helpers.get(Helper::ReturnUnit), &[out]);
        } else if ret_ty == NativeTy::F32 {
            b.ins().call(ret_f32_ref, &[out, value]);
        } else if ret_ty.is_float() {
            b.ins().call(ret_float_ref, &[out, value]);
        } else if analysis.returns_untyped {
            b.ins()
                .call(helpers.get(Helper::ReturnUntypedInt), &[out, value]);
        } else {
            let bits = extend_to_i64(&mut b, value, ret_ty);
            let kind = match analysis.returned_kind {
                Some(kind) => CellKind::of_int(kind),
                None => ret_ty.cell_kind(),
            };
            let kind = b.ins().iconst(types::I32, i64::from(kind as u32));
            b.ins().call(ret_int_ref, &[out, bits, kind]);
        }
        b.ins().return_(&[]);

        // The inner function already wrote the error into `out`.
        b.switch_to_block(err_block);
        b.ins().return_(&[]);

        b.seal_all_blocks();
        let frontend_config = module.target_config();
        b.finalize(frontend_config);
    }

    module
        .define_function(wrapper_id, ctx)
        .map_err(|e| JitError::Setup(e.to_string()))?;
    module.clear_context(ctx);
    Ok(())
}
