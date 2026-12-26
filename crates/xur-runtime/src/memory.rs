//! Bytes at an address.
//!
//! Other threads, and native code, may be changing the memory meanwhile, so
//! nothing here borrows it: each access copies the bytes it needs to or from
//! a buffer of its own.

use crate::{RunResult, RuntimeError};

/// Where a value is in memory. Every access copies: nothing keeps the bytes
/// as they are, or there at all.
#[derive(Debug, Clone)]
pub struct Place {
    address: u64,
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
        Self { address }
    }

    /// The `len` bytes at `offset` from here.
    pub(crate) fn load(&self, offset: usize, len: usize) -> RunResult<Vec<u8>> {
        // SAFETY: promised to `here`.
        unsafe { load(self.address, offset, len) }
    }

    /// Puts `bytes` at `offset` from here.
    pub(crate) fn store(&self, offset: usize, bytes: &[u8]) -> RunResult<()> {
        // SAFETY: promised to `here`.
        unsafe { store(self.address, offset, bytes) }
    }
}

/// Where `len` bytes at `offset` from `address` start, if they can be
/// anywhere.
fn start_of(address: u64, offset: usize, len: usize) -> RunResult<usize> {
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
        .map_err(|_| RuntimeError::new(format!("not enough memory for {len} byte(s)")))?;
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
