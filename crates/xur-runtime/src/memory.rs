//! Bytes at an address.
//!
//! Other threads, and native code, may be changing the memory meanwhile, so
//! nothing here borrows it: each access copies the bytes it needs to or from
//! a buffer of its own.

use std::sync::Arc;

#[cfg(doc)]
use crate::Value;
use crate::{ForeignPtr, RunResult, RuntimeError};

/// Bytes that aren't this process's memory but are found by address as it is:
/// another process, or a dump. A [`ForeignPtr`] points into one.
///
/// It only moves bytes; a [`Layout`](crate::layout::Layout) finds the fields
/// in them. A native function that returns a [`Value::ForeignPtr`] lets a
/// script write `(dump.pointer(address) as *Header).size`.
///
/// ```
/// use std::sync::{Arc, Mutex};
///
/// use xur_runtime::layout::{FieldKind, Layout};
/// use xur_runtime::{ForeignPtr, Memory, Place, RunResult, RuntimeError, Value};
///
/// /// What was in memory from `base` on.
/// struct Dump {
///     base: u64,
///     bytes: Mutex<Vec<u8>>,
/// }
///
/// impl Dump {
///     fn at(&self, address: u64, len: usize, access: impl FnOnce(&mut [u8])) -> RunResult<()> {
///         let mut bytes = self.bytes.lock().unwrap();
///         let start = address.checked_sub(self.base).map(|start| start as usize);
///         let found = start.and_then(|start| bytes.get_mut(start..start.checked_add(len)?));
///         access(found.ok_or_else(|| {
///             RuntimeError::new(format!("{address:#x} is not in the dump"))
///         })?);
///         Ok(())
///     }
/// }
///
/// impl Memory for Dump {
///     fn read(&self, address: u64, into: &mut [u8]) -> RunResult<()> {
///         self.at(address, into.len(), |bytes| into.copy_from_slice(bytes))
///     }
///     fn write(&self, address: u64, bytes: &[u8]) -> RunResult<()> {
///         self.at(address, bytes.len(), |to| to.copy_from_slice(bytes))
///     }
/// }
///
/// let dump = Arc::new(Dump { base: 0x40_0000, bytes: Mutex::new(vec![0, 0, 0, 0, 7, 0, 0, 0]) });
/// let header = Layout::new("Header")
///     .with_field("magic", FieldKind::Int { size: 4, signed: false }, None)?
///     .with_field("size", FieldKind::Int { size: 4, signed: false }, None)?;
/// let place = Place::foreign(&ForeignPtr::new(0x40_0000, dump));
/// assert_eq!(header.read_field_at(&place, 1)?, Value::Int(7u32.into()));
///
/// header.write_field_at(&place, 1, &Value::int(9))?;
/// assert_eq!(header.read_field_at(&place, 1)?, Value::Int(9u32.into()));
/// # Ok::<(), RuntimeError>(())
/// ```
pub trait Memory: Send + Sync {
    /// Fills `into` with the bytes at `address`, or fails.
    fn read(&self, address: u64, into: &mut [u8]) -> RunResult<()>;

    /// Puts `bytes` at `address`, or fails.
    fn write(&self, address: u64, bytes: &[u8]) -> RunResult<()>;
}

/// Where a value is in memory. Every access copies: nothing keeps the bytes
/// as they are, or there at all.
#[derive(Clone)]
pub struct Place {
    address: u64,
    /// `None` for this process's.
    memory: Option<Arc<dyn Memory>>,
}

impl Place {
    /// At `address` in this process.
    ///
    /// # Safety
    /// For as long as the place is used, what is read from it can be read,
    /// and what is written to it can be written and is referred to by nothing
    /// in Rust. An address that can't be one at all (null, or too high) is
    /// fine: using it is an error.
    pub unsafe fn here(address: u64) -> Self {
        Self {
            address,
            memory: None,
        }
    }

    /// Where `pointer` points.
    pub fn foreign(pointer: &ForeignPtr) -> Self {
        Self {
            address: pointer.pointer.address,
            memory: Some(Arc::clone(pointer.memory())),
        }
    }

    /// The memory it is in, unless that is this process's.
    pub(crate) fn memory(&self) -> Option<&Arc<dyn Memory>> {
        self.memory.as_ref()
    }

    /// The `len` bytes at `offset` from here.
    pub(crate) fn load(&self, offset: usize, len: usize) -> RunResult<Vec<u8>> {
        let Some(memory) = &self.memory else {
            // SAFETY: promised to `here`.
            return unsafe { load(self.address, offset, len) };
        };
        let start = foreign_start(self.address, offset, len)?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(len)
            .map_err(|_| too_little_memory(len))?;
        bytes.resize(len, 0);
        memory.read(start, &mut bytes)?;
        Ok(bytes)
    }

    /// Puts `bytes` at `offset` from here.
    pub(crate) fn store(&self, offset: usize, bytes: &[u8]) -> RunResult<()> {
        match &self.memory {
            // SAFETY: promised to `here`.
            None => unsafe { store(self.address, offset, bytes) },
            Some(memory) => memory.write(foreign_start(self.address, offset, bytes.len())?, bytes),
        }
    }
}

impl std::fmt::Debug for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Place")
            .field("address", &self.address)
            .field("is_foreign", &self.memory.is_some())
            .finish()
    }
}

/// Where `len` bytes at `offset` from `address` start in other memory, whose
/// addresses can be wider than this process's.
fn foreign_start(address: u64, offset: usize, len: usize) -> RunResult<u64> {
    if address == 0 {
        return Err(null_pointer());
    }
    address
        .checked_add(offset as u64)
        .filter(|start| start.checked_add(len as u64).is_some())
        .ok_or_else(|| RuntimeError::new(format!("{address:#x} is too near the end of memory")))
}

fn null_pointer() -> RuntimeError {
    RuntimeError::new("this pointer is null")
}

fn too_little_memory(len: usize) -> RuntimeError {
    RuntimeError::new(format!("not enough memory for {len} byte(s)"))
}

/// Where `len` bytes at `offset` from `address` start, if they can be
/// anywhere.
fn start_of(address: u64, offset: usize, len: usize) -> RunResult<usize> {
    if address == 0 {
        return Err(null_pointer());
    }
    usize::try_from(address)
        .ok()
        .and_then(|address| address.checked_add(offset))
        .filter(|start| start.checked_add(len).is_some())
        .ok_or_else(|| {
            RuntimeError::new(format!("{address:#x} is not an address on this platform"))
        })
}

/// The `len` bytes at `offset` from `address`. Fails for a null pointer and
/// for bytes past the end of memory.
///
/// # Safety
/// If that is in memory at all, the bytes can be read.
pub unsafe fn load(address: u64, offset: usize, len: usize) -> RunResult<Vec<u8>> {
    let start = start_of(address, offset, len)?;
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| too_little_memory(len))?;
    // SAFETY: the caller vouches that these bytes are readable; `bytes` has room for `len`, all of which the copy initialises.
    unsafe {
        std::ptr::copy_nonoverlapping(start as *const u8, bytes.as_mut_ptr(), len);
        bytes.set_len(len);
    }
    Ok(bytes)
}

/// Puts `bytes` at `offset` from `address`. Fails as [`load`] does.
///
/// # Safety
/// If that is in memory at all, the bytes can be written, and nothing in Rust
/// holds a reference to them.
pub unsafe fn store(address: u64, offset: usize, bytes: &[u8]) -> RunResult<()> {
    let start = start_of(address, offset, bytes.len())?;
    // SAFETY: the caller vouches that these bytes are writable; `bytes` is a buffer of ours, which nothing else points at.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), start as *mut u8, bytes.len());
    }
    Ok(())
}
