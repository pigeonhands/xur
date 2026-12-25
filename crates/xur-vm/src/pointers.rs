//! Following pointers: `*p`, `p.field` and `p.field = value`.

use xur_resolve::DefId;
use xur_runtime::{Pointee, Pointer, RunResult, RuntimeError, Value};
use xur_span::Symbol;

use crate::interp::Interp;

impl Interp<'_> {
    /// `*pointer`: a copy of what it points at.
    pub(crate) fn dereference(&self, pointer: Pointer) -> RunResult<Value> {
        match pointer.pointee {
            Pointee::Struct(def) => self.struct_memory(def)?.read(pointer.address),
            pointee @ (Pointee::Unknown | Pointee::Prim(_) | Pointee::Pointer) => self
                .shared
                .registry
                .host_memory()
                .ok_or_else(no_memory)?
                .read_scalar(pointee, pointer.address),
        }
    }

    /// `pointer.field`, reading only that field. `None` if what it points at
    /// is not known to have one.
    pub(crate) fn pointer_field(
        &self,
        pointer: Pointer,
        field: Symbol,
    ) -> Option<RunResult<Value>> {
        let (def, index) = self.pointee_field(pointer, field)?;
        Some(
            self.struct_memory(def)
                .and_then(|layout| layout.read_field(pointer.address, index)),
        )
    }

    /// `pointer.field = value`, writing only that field. `None` if what it
    /// points at is not known to have one.
    pub(crate) fn set_pointer_field(
        &self,
        pointer: Pointer,
        field: Symbol,
        value: Value,
    ) -> Option<RunResult<()>> {
        let (def, index) = self.pointee_field(pointer, field)?;
        Some(self.coerce_field(def, index, value).and_then(|value| {
            self.struct_memory(def)?
                .write_field(pointer.address, index, &value)
        }))
    }

    /// The struct `pointer` points at and the index of its `field`.
    fn pointee_field(&self, pointer: Pointer, field: Symbol) -> Option<(DefId, usize)> {
        let Pointee::Struct(def) = pointer.pointee else {
            return None;
        };
        // A tuple struct's fields are numbered; the layout knows how many.
        let index = self.adt_field_index(def, field, usize::MAX)?;
        Some((def, index))
    }
}

pub(crate) fn no_memory() -> RuntimeError {
    RuntimeError::new("this program has no access to memory, so it can't follow a pointer")
}

/// What to add to the error for a field of `value`, if it is a pointer that
/// doesn't say what it points at.
pub(crate) fn cast_hint(value: &Value) -> &'static str {
    match value {
        Value::Ptr(pointer) if pointer.pointee == Pointee::Unknown => {
            ": cast it to what it points at first, as in `p as *Header`"
        }
        _ => "",
    }
}
