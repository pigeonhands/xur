//! A script module `other`: memory that isn't this process's, for tests.
//!
//! It is 256 bytes, all `0xAA`, from address `0x1000`. `other::pointer(address)`
//! points into it, and `other::writes()` lists what was written, as
//! `address:length`.

use std::sync::{Arc, Mutex};

use xur_runtime::{ForeignPtr, Memory, Registry, RunResult, RuntimeError};

const BASE: u64 = 0x1000;

struct Bytes {
    bytes: Mutex<Vec<u8>>,
    writes: Mutex<Vec<String>>,
}

impl Bytes {
    /// Runs `access` on the `len` bytes at `address`, if they are all here.
    fn with(&self, address: u64, len: usize, access: impl FnOnce(&mut [u8])) -> RunResult<()> {
        let mut bytes = self.bytes.lock().unwrap();
        let there = address
            .checked_sub(BASE)
            .and_then(|start| bytes.get_mut(start as usize..start as usize + len))
            .ok_or_else(|| RuntimeError::new(format!("nothing at {address:#x}")))?;
        access(there);
        Ok(())
    }
}

impl Memory for Bytes {
    fn read(&self, address: u64, into: &mut [u8]) -> RunResult<()> {
        self.with(address, into.len(), |bytes| into.copy_from_slice(bytes))
    }

    fn write(&self, address: u64, bytes: &[u8]) -> RunResult<()> {
        self.with(address, bytes.len(), |to| to.copy_from_slice(bytes))?;
        let write = format!("{address:x}:{}", bytes.len());
        self.writes.lock().unwrap().push(write);
        Ok(())
    }
}

/// Adds `other`, and `another`, which is the same but separate.
pub(crate) fn register(registry: &Registry) {
    for name in ["other", "another"] {
        let bytes = Arc::new(Bytes {
            bytes: Mutex::new(vec![0xAA; 256]),
            writes: Mutex::default(),
        });
        let written = Arc::clone(&bytes);
        registry
            .module(name)
            .named_function("pointer", &["address"], move |address: u64| {
                ForeignPtr::new(address, bytes.clone())
            })
            .named_function("writes", &[], move || {
                std::mem::take(&mut *written.writes.lock().unwrap()).join(" ")
            });
    }
}
