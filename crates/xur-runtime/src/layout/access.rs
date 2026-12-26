//! Structs in the process's memory, read and written a field at a time.

use std::sync::Arc;

use xur_resolve::{DefId, PrimTy, RtType};

use super::{Field, FieldKind, Layout, LayoutData};
use crate::memory::{load, store};
use crate::{Context, HostMemory, Pointee, RunResult, RuntimeError, StructMemory, Value};

pub use crate::host_memory::FieldPlace;

/// The memory of this process, by address.
#[derive(Debug)]
pub struct ProcessMemory;

impl HostMemory for ProcessMemory {
    fn read_scalar(&self, pointee: Pointee, address: u64) -> RunResult<Value> {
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
        native_order.read_field(&field, &here(address, 0, field.kind.size())?, 0)
    }

    fn layout(&self, cx: &dyn Context, def: DefId) -> RunResult<Arc<dyn StructMemory>> {
        Ok(Arc::new(Layout::of_struct(cx, def)?))
    }
}

impl StructMemory for Layout {
    fn read(&self, address: u64) -> RunResult<Value> {
        Layout::read(self, &here(address, 0, self.0.size)?, 0)
    }

    fn read_field(&self, address: u64, index: usize) -> RunResult<Value> {
        let field = self.field_at_index(index)?;
        let bytes = here(address, field.offset, field.kind.size())?;
        Layout::read_field(self, field, &bytes, 0)
    }

    fn write_field(&self, address: u64, index: usize, value: &Value) -> RunResult<()> {
        // Everything is converted before anything is stored.
        let mut parts = Vec::new();
        self.encode_parts(self.field_at_index(index)?, value, 0, &mut parts)?;
        for (offset, bytes) in parts {
            if here(address, offset, bytes.len())? != bytes {
                put(address, offset, &bytes)?;
            }
        }
        Ok(())
    }

    fn place(&self, index: usize) -> Option<FieldPlace> {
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
}

impl Layout {
    fn field_at_index(&self, index: usize) -> RunResult<&Field> {
        self.0
            .fields
            .get(index)
            .ok_or_else(|| RuntimeError::new(format!("`{}` has no field {index}", self.0.name)))
    }

    /// Adds the bytes `value` has as `field`, with their offsets from the
    /// start of what holds this struct at `base`: a part for each number or
    /// the like in it, and none for the padding between.
    fn encode_parts(
        &self,
        field: &Field,
        value: &Value,
        base: usize,
        parts: &mut Vec<(usize, Vec<u8>)>,
    ) -> RunResult<()> {
        let offset = base + field.offset;
        match (&field.kind, value) {
            (FieldKind::Struct(inner), Value::Adt(adt)) if inner.0.ctor == Some(adt.ctor) => {
                for (field, value) in inner.0.fields.iter().zip(&adt.fields) {
                    inner.encode_parts(field, value, offset, parts)?;
                }
            }
            _ => {
                let bytes = self.encode(field, value, |value| format!("a {}", value.kind()))?;
                parts.push((offset, bytes));
            }
        }
        Ok(())
    }
}

/// The `len` bytes at `offset` from `address`, where a script says there is
/// something to read.
fn here(address: u64, offset: usize, len: usize) -> RunResult<Vec<u8>> {
    // SAFETY: the script vouches for the address, as for every raw read.
    unsafe { load(address, offset, len) }
}

/// Puts `bytes` at `offset` from `address`, where a script says they can go.
fn put(address: u64, offset: usize, bytes: &[u8]) -> RunResult<()> {
    // SAFETY: the script vouches for the address, as for every raw write.
    unsafe { store(address, offset, bytes) }
}
