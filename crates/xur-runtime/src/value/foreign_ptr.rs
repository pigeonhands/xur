//! Pointers into memory other than this process's.

use std::fmt;
use std::sync::Arc;

use super::Pointer;
use crate::convert::type_error;
use crate::{Memory, RuntimeError};

/// A pointer into a [`Memory`], such as another process's. Its address means
/// nothing here, so nothing that takes a pointer of this process takes one.
#[derive(Clone)]
pub struct ForeignPtr {
    pub pointer: Pointer,
    memory: Arc<dyn Memory>,
}

impl ForeignPtr {
    /// The pointer to `address` in `memory`, with nothing known of what is
    /// there.
    pub fn new(address: u64, memory: Arc<dyn Memory>) -> Self {
        Self {
            pointer: Pointer::untyped(address),
            memory,
        }
    }

    /// `pointer`, in the same memory as this one.
    pub fn with_pointer(&self, pointer: Pointer) -> Self {
        Self {
            pointer,
            memory: Arc::clone(&self.memory),
        }
    }

    pub fn memory(&self) -> &Arc<dyn Memory> {
        &self.memory
    }

    /// The error for one given where a pointer into this process is needed.
    pub fn not_here() -> RuntimeError {
        type_error("expected a pointer into this process, found one into other memory")
    }

    /// Whether this points into `memory`: that very one, not another that
    /// reaches the same bytes.
    pub fn is_in(&self, memory: &Arc<dyn Memory>) -> bool {
        std::ptr::addr_eq(Arc::as_ptr(&self.memory), Arc::as_ptr(memory))
    }
}

/// Two are equal if they are the same address in the same memory, whatever
/// each points at.
impl PartialEq for ForeignPtr {
    fn eq(&self, other: &Self) -> bool {
        self.pointer == other.pointer && self.is_in(&other.memory)
    }
}

impl fmt::Debug for ForeignPtr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ForeignPtr")
            .field("pointer", &self.pointer)
            .finish_non_exhaustive()
    }
}
