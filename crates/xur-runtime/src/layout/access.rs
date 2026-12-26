//! Structs in memory, read and written a field at a time.

use std::sync::Arc;

use xur_resolve::{DefId, PrimTy, RtType};

use super::{Field, FieldKind, Layout, LayoutData, Target};
use crate::{Place, Pointee, RunResult, RuntimeError, Value};

/// Where a field is, by its distance in bytes from the start of its struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPlace {
    /// A number or a bool of `size` bytes, in this machine's byte order. A
    /// bool is true if its byte isn't zero.
    Scalar { offset: usize, size: usize },
    /// A struct.
    Struct { offset: usize, def: DefId },
}

/// The number, bool or pointer at `place`. Raises for a `pointee` with no
/// value of a fixed size, a struct included (see [`Layout::read_at`]).
pub fn read_scalar_at(pointee: Pointee, place: &Place) -> RunResult<Value> {
    let kind = match pointee {
        Pointee::Prim(prim) => FieldKind::from_rt_type(&RtType::Prim(prim)).ok_or_else(|| {
            RuntimeError::new(format!(
                "a `{}` has no fixed size in memory, so it can't be read through a pointer{}",
                prim.name(),
                match prim {
                    PrimTy::Str | PrimTy::Bytes => ": use `mem::read_bytes`",
                    PrimTy::Bool
                    | PrimTy::Int(_)
                    | PrimTy::Float(_)
                    | PrimTy::Map
                    | PrimTy::Record
                    | PrimTy::Type => "",
                }
            ))
        })?,
        Pointee::Pointer => FieldKind::Pointer(RtType::Ptr(Box::new(RtType::Any))),
        Pointee::Unknown | Pointee::Struct(_) => {
            return Err(RuntimeError::new(
                "this pointer doesn't say what it points at: cast it first, \
                 as in `p as *u32`",
            ));
        }
    };
    let field = Field {
        name: String::new(),
        kind,
        at: None,
        offset: 0,
    };
    let native_order = Layout(Arc::new(LayoutData::empty(String::new(), None)));
    native_order.read_field(
        &field,
        &place.load(0, field.kind.size())?,
        0,
        place.memory(),
    )
}

impl Layout {
    /// A copy of the whole struct at `place`.
    pub fn read_at(&self, place: &Place) -> RunResult<Value> {
        self.read_from(&place.load(0, self.0.size)?, 0, place.memory())
    }

    /// The field `index` of the struct at `place`, reading no other. Fields
    /// are numbered in declaration order.
    pub fn read_field_at(&self, place: &Place, index: usize) -> RunResult<Value> {
        let field = self.field_at_index(index)?;
        let bytes = place.load(field.offset, field.kind.size())?;
        self.read_field(field, &bytes, 0, place.memory())
    }

    /// Stores `value`, already of the field's type, in the field `index` of
    /// the struct at `place`. Parts of the field that hold their new value
    /// already are not written. If `value` doesn't fit, nothing is.
    pub fn write_field_at(&self, place: &Place, index: usize, value: &Value) -> RunResult<()> {
        // Everything is converted before anything is stored.
        let mut parts = Vec::new();
        self.encode_parts(self.field_at_index(index)?, value, place, 0, &mut parts)?;
        for (offset, bytes) in parts {
            if place.load(offset, bytes.len())? != bytes {
                place.store(offset, &bytes)?;
            }
        }
        Ok(())
    }

    /// Where the field `index` is, if reading or writing its bytes there is all
    /// that [`read_field_at`](Self::read_field_at) and
    /// [`write_field_at`](Self::write_field_at) do in this process: compiled
    /// code then does it itself.
    pub fn field_place(&self, index: usize) -> Option<FieldPlace> {
        let Field { kind, offset, .. } = self.0.fields.get(index)?;
        let offset = *offset;
        match kind {
            // A single byte has no order.
            FieldKind::Int { .. } | FieldKind::Float { .. } | FieldKind::Bool
                if kind.size() > 1 && self.0.big_endian != cfg!(target_endian = "big") =>
            {
                None
            }
            FieldKind::Int { .. } | FieldKind::Float { .. } | FieldKind::Bool => {
                Some(FieldPlace::Scalar {
                    offset,
                    size: kind.size(),
                })
            }
            FieldKind::Struct(inner) => Some(FieldPlace::Struct {
                offset,
                def: inner.0.ctor?,
            }),
            FieldKind::Bytes(_) | FieldKind::Pointer(_) => None,
        }
    }

    fn field_at_index(&self, index: usize) -> RunResult<&Field> {
        self.0
            .fields
            .get(index)
            .ok_or_else(|| RuntimeError::new(format!("`{}` has no field {index}", self.0.name)))
    }

    /// Adds the bytes `value` has as `field` of a struct at `place`, with their offsets from the
    /// start of what holds this struct at `base`: a part for each number or
    /// the like in it, and none for the padding between.
    fn encode_parts(
        &self,
        field: &Field,
        value: &Value,
        place: &Place,
        base: usize,
        parts: &mut Vec<(usize, Vec<u8>)>,
    ) -> RunResult<()> {
        let offset = base + field.offset;
        match (&field.kind, value) {
            (FieldKind::Struct(inner), Value::Adt(adt)) if inner.0.ctor == Some(adt.ctor) => {
                for (field, value) in inner.0.fields.iter().zip(&adt.fields) {
                    inner.encode_parts(field, value, place, offset, parts)?;
                }
            }
            _ => {
                let bytes = self.encode(field, value, Target::Place(place), |value| {
                    format!("a {}", value.kind())
                })?;
                parts.push((offset, bytes));
            }
        }
        Ok(())
    }
}
