//! Mono methods that return a `ref`, called by name.
//!
//! Such a call gives a script the value the `ref` leads to, as a C# caller
//! that writes `int slot = Slot();` gets it. The method's metadata says it
//! returns a `ref`, and to what.

use std::collections::HashMap;
use std::sync::Mutex;

use hao_runtime::{
    Backend, CallTarget, Error, HandleCallArgument, HandleCallResult, HandleCallResultKind, Result,
    Runtime, memory,
};
use hooking::native::Type;

use crate::stub::native_hook::metadata::{self, ManagedMethod};

/// The type of the value behind the `ref` that `method` returns, read from
/// its metadata once; `None` for a method that returns none, one whose
/// metadata can't be read, and on CoreCLR, where a call gives the address.
pub(super) fn value_type(runtime: &Runtime, method: &'static ManagedMethod) -> Option<Type> {
    static VALUE_TYPES: Mutex<Option<HashMap<&ManagedMethod, Option<Type>>>> = Mutex::new(None);
    if runtime.backend() != Backend::Mono {
        return None;
    }
    xur_runtime::lock(&VALUE_TYPES)
        .get_or_insert_with(HashMap::new)
        .entry(method)
        .or_insert_with(|| metadata::shape(method).ok()?.behind_returned_ref)
        .clone()
}

/// Calls `target`, which returns a `ref` to a `value_type`, and gives the
/// value as an integer: of the type's width and sign, or the first eight
/// bytes of anything else.
///
/// # Safety
/// As for [`Runtime::call_managed`].
pub(super) unsafe fn call(
    runtime: &Runtime,
    target: CallTarget<'_>,
    arguments: &[HandleCallArgument<'_>],
    result_kind: HandleCallResultKind,
    value_type: &Type,
) -> Result<HandleCallResult> {
    match result_kind {
        HandleCallResultKind::Nothing | HandleCallResultKind::Integer => {}
        HandleCallResultKind::Float32
        | HandleCallResultKind::Float64
        | HandleCallResultKind::String
        | HandleCallResultKind::Handle => {
            return Err(Error::Other(format!(
                "the method returns a `ref` to `{value_type}`, not what the call asks for"
            )));
        }
    }
    // The `ref` can lead into an object: that stays where it is until the
    // value has been read.
    runtime.with_objects_held(|| {
        // SAFETY: the caller's contract; a `ref` is returned as an address.
        let returned = unsafe { runtime.call_managed(target, arguments, result_kind) }?;
        let HandleCallResult::Integer(address) = returned else {
            return Ok(returned);
        };
        let integer_type = if value_type.is_integer() {
            value_type.clone()
        } else {
            match value_type.size() {
                4..8 => Type::U32,
                8.. => Type::U64,
                2..4 => Type::U16,
                _ => Type::U8,
            }
        };
        // SAFETY: a value at least that large is behind the `ref`.
        let value = unsafe { memory::read_value_at(&integer_type, address as usize) }?;
        Ok(HandleCallResult::Integer(
            value.as_i128().unwrap_or_default() as u64,
        ))
    })?
}
