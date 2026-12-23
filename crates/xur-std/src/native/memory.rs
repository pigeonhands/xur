//! Reading and writing one native value at an address.

use std::os::raw::c_void;

use xur_runtime::marshal::Raise;
use xur_runtime::registry::ModuleBuilder;
use xur_runtime::{RunResult, RuntimeError};

use super::structs::{FieldInput, FieldValue, field_value};
use super::{Address, ffi};

/// `address` as the place of a value of type `ty`: not null, and `ty` a type
/// that has values.
fn place(what: &str, ty: &ffi::Type, address: &Address) -> RunResult<*mut c_void> {
    if matches!(ty, ffi::Type::Void) {
        return Err(RuntimeError::new(format!("{what}: `void` has no value")));
    }
    if address.0 == 0 {
        return Err(RuntimeError::new(format!("{what}: the address is null")));
    }
    Ok(address.0 as *mut c_void)
}

pub(super) fn register(native: &mut ModuleBuilder<'_>) {
    native
        // The value of native type `ty` at `address` (which may be
        // unaligned): a number, a pointer, or a struct copied field by field.
        .named_function(
            "read",
            &["ty", "address"],
            |ty: ffi::Type, address: Address| -> Raise<FieldValue> {
                Raise(place("read", &ty, &address).map(|pointer| {
                    // SAFETY: the script vouches that a value of type `ty`
                    // is readable at `address`, as for every raw read; the
                    // read itself allows any alignment.
                    field_value(unsafe { ffi::Value::read(&ty, pointer) })
                }))
            },
        )
        // Write `value` at `address` laid out as native type `ty`. An
        // integer must fit the type's width.
        .named_function(
            "write",
            &["ty", "address", "value"],
            |ty: ffi::Type, address: Address, value: FieldInput| -> Raise<()> {
                Raise(place("write", &ty, &address).and_then(|pointer| {
                    let value = value.into_checked_native(&ty)?;
                    // SAFETY: the script vouches that a value of type `ty`
                    // is writable at `address`, as for every raw write;
                    // `value` has that type, so its size.
                    unsafe { value.write_to(pointer) };
                    Ok(())
                }))
            },
        );
}
