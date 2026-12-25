//! Structs in the process's memory, read and written a field at a time.
//!
//! Other threads, and native code, may be changing the memory meanwhile, so
//! nothing here borrows it: each access copies the bytes it needs to or from
//! a buffer of its own.

use std::sync::Arc;

use xur_resolve::{DefId, PrimTy, RtType};
use xur_runtime::{
    Context, FieldPlace, HostMemory, Pointee, RunResult, RuntimeError, StructMemory, Value,
};

use super::{Field, Kind, Layout, LayoutData, layout_of_def};

/// The memory of this process, by address.
pub(crate) struct ProcessMemory;

impl HostMemory for ProcessMemory {
    fn read_scalar(&self, pointee: Pointee, address: u64) -> RunResult<Value> {
        let kind = match pointee {
            Pointee::Prim(prim) => Kind::from_rt_type(&RtType::Prim(prim)).ok_or_else(|| {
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
            Pointee::Pointer => Kind::Pointer(RtType::Ptr(Box::new(RtType::Any))),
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
        native_order.read_field(&field, &load(address, 0, field.kind.size())?, 0)
    }

    fn layout(&self, cx: &dyn Context, def: DefId) -> RunResult<Arc<dyn StructMemory>> {
        Ok(Arc::new(layout_of_def(cx, def, 0)?))
    }
}

impl StructMemory for Layout {
    fn read(&self, address: u64) -> RunResult<Value> {
        Layout::read(self, &load(address, 0, self.0.size)?, 0)
    }

    fn read_field(&self, address: u64, index: usize) -> RunResult<Value> {
        let field = self.field_at_index(index)?;
        let bytes = load(address, field.offset, field.kind.size())?;
        Layout::read_field(self, field, &bytes, 0)
    }

    fn write_field(&self, address: u64, index: usize, value: &Value) -> RunResult<()> {
        // Everything is converted before anything is stored.
        let mut parts = Vec::new();
        self.encode_parts(self.field_at_index(index)?, value, 0, &mut parts)?;
        for (offset, bytes) in parts {
            if load(address, offset, bytes.len())? != bytes {
                store(address, offset, &bytes)?;
            }
        }
        Ok(())
    }

    fn place(&self, index: usize) -> Option<FieldPlace> {
        let Field { kind, offset, .. } = self.0.fields.get(index)?;
        let offset = *offset;
        match kind {
            // A single byte has no order.
            Kind::Int { .. } | Kind::Float { .. } | Kind::Bool
                if kind.size() > 1 && self.0.big_endian != cfg!(target_endian = "big") =>
            {
                None
            }
            Kind::Int { .. } | Kind::Float { .. } | Kind::Bool => Some(FieldPlace::Scalar {
                offset,
                size: kind.size(),
            }),
            Kind::Struct(inner) => Some(FieldPlace::Struct {
                offset,
                def: inner.0.ctor?,
            }),
            Kind::Bytes(_) | Kind::Pointer(_) => None,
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
            (Kind::Struct(inner), Value::Adt(adt)) if inner.0.ctor == Some(adt.ctor) => {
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

/// Where `len` bytes at `offset` from `address` start, if they can be
/// anywhere.
fn place(address: u64, offset: usize, len: usize) -> RunResult<usize> {
    if address == 0 {
        return Err(RuntimeError::new("this pointer is null"));
    }
    usize::try_from(address)
        .ok()
        .and_then(|address| address.checked_add(offset))
        .filter(|start| start.checked_add(len).is_some())
        .ok_or_else(|| {
            RuntimeError::new(format!("{address:#x} is not an address on this platform"))
        })
}

/// The `len` bytes at `offset` from `address`.
pub(crate) fn load(address: u64, offset: usize, len: usize) -> RunResult<Vec<u8>> {
    let start = place(address, offset, len)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| RuntimeError::new(format!("not enough memory for {len} byte(s)")))?;
    // SAFETY: the script vouches that these bytes are readable, as for every
    // raw read; `bytes` has room for `len`, all of which the copy initialises.
    unsafe {
        std::ptr::copy_nonoverlapping(start as *const u8, bytes.as_mut_ptr(), len);
        bytes.set_len(len);
    }
    Ok(bytes)
}

/// Puts `bytes` at `offset` from `address`.
pub(crate) fn store(address: u64, offset: usize, bytes: &[u8]) -> RunResult<()> {
    let start = place(address, offset, bytes.len())?;
    // SAFETY: the script vouches that these bytes are writable, as for every
    // raw write; `bytes` is a buffer of ours, which nothing else points at.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), start as *mut u8, bytes.len());
    }
    Ok(())
}
