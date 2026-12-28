//! Runtime helpers the JIT-compiled code calls back into. Their addresses are
//! registered with Cranelift by the `HELPER_*` names in `xur_jit`.

mod build;
mod calls;
mod direct;
mod frame;
mod iter;
mod marshal;
mod misc;
mod ops;
mod panics;

use build::*;
use calls::*;
use direct::*;
use frame::*;
use iter::*;
use marshal::*;
pub(crate) use misc::interp_layout;
use misc::*;
use ops::*;
pub(super) use panics::take_panic;
use panics::{guarded, guarded_infallible};

use super::{Frame, Interp, built_values};
use crate::records::RecordArgs;
use std::sync::Arc;
use xur_bytecode::DefRef;
use xur_bytecode::IntKind;
use xur_jit::{CellKind, ResultKind, ScalarConst};
use xur_resolve::{DefId, NativeTypeId};
use xur_runtime::{IntValue, Record, RunResult, RuntimeError, Value};
use xur_span::{Span, Symbol};

/// The runtime helpers available to compiled code, by name and address.
pub(crate) fn symbols() -> Vec<(&'static str, *const u8)> {
    use xur_jit::Helper;
    // Each helper's name comes from its `Helper` variant (shared with the
    // JIT's import declarations); the body must match the variant's ABI.
    vec![
        (Helper::RegI64.name(), reg_i64 as *const u8),
        (Helper::RegF64.name(), reg_f64 as *const u8),
        (Helper::RegValuePtr.name(), reg_value_ptr as *const u8),
        (Helper::ReturnInt.name(), return_int as *const u8),
        (Helper::ReturnFloat.name(), return_float as *const u8),
        (
            Helper::ReturnUntypedInt.name(),
            return_untyped_int as *const u8,
        ),
        (Helper::ReturnF32.name(), return_f32 as *const u8),
        (Helper::ReturnBool.name(), return_bool as *const u8),
        (Helper::ReturnUnit.name(), return_unit as *const u8),
        (Helper::ReturnValue.name(), return_value as *const u8),
        (Helper::Raise.name(), raise as *const u8),
        (Helper::ErrorAt.name(), error_at as *const u8),
        (Helper::InterruptFlag.name(), interrupt_flag as *const u8),
        (Helper::Interrupted.name(), interrupted as *const u8),
        (Helper::RaiseCast.name(), raise_cast as *const u8),
        (Helper::Call.name(), call as *const u8),
        (Helper::CallHeap.name(), call_heap as *const u8),
        (Helper::TakeCallResult.name(), take_call_result as *const u8),
        (Helper::MethodCall.name(), method_call as *const u8),
        (Helper::CallDynamic.name(), call_dynamic as *const u8),
        (
            Helper::CallDynamicHeap.name(),
            call_dynamic_heap as *const u8,
        ),
        (Helper::IterStart.name(), iter_start as *const u8),
        (Helper::IterNext.name(), iter_next as *const u8),
        (Helper::IterNextHeap.name(), iter_next_heap as *const u8),
        (Helper::MethodCallHeap.name(), method_call_heap as *const u8),
        (Helper::Binary.name(), binary as *const u8),
        (Helper::BinaryHeap.name(), binary_heap as *const u8),
        (Helper::Field.name(), field as *const u8),
        (Helper::FieldHeap.name(), field_heap as *const u8),
        (Helper::Def.name(), def as *const u8),
        (Helper::DefHeap.name(), def_heap as *const u8),
        (Helper::Index.name(), index as *const u8),
        (Helper::IndexHeap.name(), index_heap as *const u8),
        (Helper::SetIndex.name(), set_index as *const u8),
        (Helper::CheckType.name(), check_type as *const u8),
        (Helper::CheckSlot.name(), check_slot as *const u8),
        (Helper::AssignSlot.name(), assign_slot as *const u8),
        (Helper::CheckParam.name(), check_param as *const u8),
        (
            Helper::BuildCollection.name(),
            build_collection as *const u8,
        ),
        (Helper::SetField.name(), set_field as *const u8),
        (Helper::NewStr.name(), new_str as *const u8),
        (Helper::NewBytes.name(), new_bytes as *const u8),
        (Helper::NewScalar.name(), new_scalar as *const u8),
        (Helper::Closure.name(), closure as *const u8),
        (Helper::BuildRange.name(), build_range as *const u8),
        (Helper::CloneSlot.name(), clone_slot as *const u8),
        (Helper::BuildTypedList.name(), build_typed_list as *const u8),
        (Helper::StoreCaptures.name(), store_captures as *const u8),
        (Helper::DropValues.name(), drop_values as *const u8),
        (Helper::Project.name(), project as *const u8),
        (Helper::ProjectHeap.name(), project_heap as *const u8),
        (Helper::BuildAdt.name(), build_adt as *const u8),
        (Helper::BuildRecordLit.name(), build_record_lit as *const u8),
        (Helper::BuildRecord.name(), build_record as *const u8),
        (Helper::IsCtor.name(), is_ctor as *const u8),
        (Helper::IsTuple.name(), is_tuple as *const u8),
        (Helper::IsList.name(), is_list as *const u8),
        (Helper::IsRecord.name(), is_record as *const u8),
        (Helper::RecordArity.name(), record_arity as *const u8),
        (Helper::PointerTo.name(), pointer_to as *const u8),
        (Helper::ReadField.name(), read_field as *const u8),
        (Helper::WriteField.name(), write_field as *const u8),
        (Helper::ReadItem.name(), read_item as *const u8),
        (Helper::WriteItem.name(), write_item as *const u8),
        (Helper::PushItem.name(), push_item as *const u8),
        (Helper::RecordTry.name(), record_try as *const u8),
        (Helper::IsTryUnwrap.name(), is_try_unwrap as *const u8),
        (
            Helper::IsTryUnwrapHeap.name(),
            is_try_unwrap_heap as *const u8,
        ),
        (Helper::Fround.name(), fround as *const u8),
        (Helper::Frem.name(), frem as *const u8),
        (Helper::Enter.name(), enter as *const u8),
        (Helper::Exit.name(), exit as *const u8),
    ]
}
