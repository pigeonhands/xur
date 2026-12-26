//! Following pointers: `*p`, `p.field` and `p.field = value`, in this process
//! or in the memory a [`ForeignPtr`](xur_runtime::ForeignPtr) is into.
//!
//! A `pointer` below is a value that is one of either kind.

use xur_resolve::DefId;
use xur_runtime::layout::read_scalar_at;
use xur_runtime::{Place, Pointee, RunResult, RuntimeError, Value};
use xur_span::Symbol;

use crate::interp::Interp;

impl Interp<'_> {
    /// `*pointer`: a copy of what it points at.
    pub(crate) fn dereference(&self, pointer: &Value) -> RunResult<Value> {
        let place = self.place(pointer)?;
        match pointee(pointer) {
            Pointee::Struct(def) => self.struct_layout(def)?.read_at(&place),
            pointee @ (Pointee::Unknown | Pointee::Prim(_) | Pointee::Pointer) => {
                read_scalar_at(pointee, &place)
            }
        }
    }

    /// `pointer.field`, reading only that field. `None` if what it points at
    /// is not known to have one.
    pub(crate) fn pointer_field(&self, pointer: &Value, field: Symbol) -> Option<RunResult<Value>> {
        let (def, index) = self.pointee_field(pointer, field)?;
        Some(
            self.place(pointer)
                .and_then(|place| self.struct_layout(def)?.read_field_at(&place, index)),
        )
    }

    /// `pointer.field = value`, writing only that field. `None` if what it
    /// points at is not known to have one.
    pub(crate) fn set_pointer_field(
        &self,
        pointer: &Value,
        field: Symbol,
        value: Value,
    ) -> Option<RunResult<()>> {
        let (def, index) = self.pointee_field(pointer, field)?;
        Some(self.coerce_field(def, index, value).and_then(|value| {
            let place = self.place(pointer)?;
            self.struct_layout(def)?
                .write_field_at(&place, index, &value)
        }))
    }

    /// The struct `pointer` points at and the index of its `field`.
    fn pointee_field(&self, pointer: &Value, field: Symbol) -> Option<(DefId, usize)> {
        let Pointee::Struct(def) = pointee(pointer) else {
            return None;
        };
        // A tuple struct's fields are numbered; the layout knows how many.
        let index = self.adt_field_index(def, field, usize::MAX)?;
        Some((def, index))
    }

    /// Where `pointer` points, if the program may go there.
    fn place(&self, pointer: &Value) -> RunResult<Place> {
        let address = match pointer {
            // To have the pointer is to be let into its memory.
            Value::ForeignPtr(foreign) => return Ok(Place::foreign(foreign)),
            Value::Ptr(pointer) => pointer.address,
            other => {
                return Err(RuntimeError::new(format!(
                    "cannot dereference {}",
                    other.kind()
                )));
            }
        };
        if !self.shared.registry.allows_memory_access() {
            return Err(RuntimeError::new(
                "this program has no access to memory, so it can't follow a pointer",
            ));
        }
        // SAFETY: a program that follows a pointer vouches for what is there,
        // as for every raw read and write, and its host allows it to.
        Ok(unsafe { Place::here(address) })
    }
}

/// What `pointer` says it points at.
fn pointee(pointer: &Value) -> Pointee {
    pointer
        .as_pointer()
        .map_or(Pointee::Unknown, |pointer| pointer.pointee)
}

/// What to add to the error for a field of `value`, if it is a pointer that
/// doesn't say what it points at.
pub(crate) fn cast_hint(value: &Value) -> &'static str {
    match value.as_pointer() {
        Some(pointer) if pointer.pointee == Pointee::Unknown => {
            ": cast it to what it points at first, as in `p as *Header`"
        }
        Some(_) | None => "",
    }
}
