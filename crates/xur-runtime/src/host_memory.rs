//! Reading and writing what a pointer points at.
//!
//! The VM dereferences pointers through what the registry has for it (see
//! [`Registry::set_host_memory`](crate::Registry::set_host_memory)). A host
//! that sets nothing has programs that can hold a pointer and not follow it.

use std::sync::Arc;

use xur_resolve::DefId;

use crate::{Context, Pointee, RunResult, Value};

/// Access to the process's memory. An address is only checked for being
/// one: that something of the type is there is the program's claim.
pub trait HostMemory: Send + Sync {
    /// The number, bool or pointer at `address`. Raises for a `pointee` with
    /// no value of a fixed size, a struct included (see [`layout`](Self::layout)).
    fn read_scalar(&self, pointee: Pointee, address: u64) -> RunResult<Value>;

    /// How the struct `def` is laid out. It depends only on the program, so
    /// the VM keeps it.
    fn layout(&self, cx: &dyn Context, def: DefId) -> RunResult<Arc<dyn StructMemory>>;
}

/// A struct's values in memory. Fields are given by their index, in
/// declaration order.
pub trait StructMemory: Send + Sync {
    /// A copy of the whole struct at `address`.
    fn read(&self, address: u64) -> RunResult<Value>;

    /// The field `index` of the struct at `address`, reading no other.
    fn read_field(&self, address: u64, index: usize) -> RunResult<Value>;

    /// Stores `value`, already of the field's type, in the field `index` of
    /// the struct at `address`. Parts of the field that hold their new value
    /// already are not written. On an error nothing is.
    fn write_field(&self, address: u64, index: usize, value: &Value) -> RunResult<()>;

    /// Where the field `index` is, if an address is one in this process and
    /// reading or writing its bytes there is all that
    /// [`read_field`](Self::read_field) and [`write_field`](Self::write_field)
    /// do: compiled code then does it itself. `None`, the default, has it
    /// call them.
    fn place(&self, _index: usize) -> Option<FieldPlace> {
        None
    }
}

/// Where a field is, by its distance in bytes from the start of its struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FieldPlace {
    /// A number or a bool of `size` bytes, in this machine's byte order. A
    /// bool is true if its byte isn't zero.
    Scalar { offset: usize, size: usize },
    /// A struct.
    Struct { offset: usize, def: DefId },
}
