//! The memory a compiler holds for what it built, counted.
//!
//! A [`Jit`](crate::Jit) asks the system for the memory its code and data
//! go in, and gives it back when it is freed ([`Jit::free`](crate::Jit::free)).
//! [`MemoryUse`] says how much it holds at any moment, and goes on saying so
//! after the compiler is gone: zero, once the memory was given back.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use cranelift_jit::{BranchProtection, JITMemoryKind, JITMemoryProvider, SystemMemoryProvider};
use cranelift_module::ModuleResult;

/// How much memory one compiler holds for the code and data it built. A
/// handle, good after the compiler is freed (see
/// [`Jit::memory_use`](crate::Jit::memory_use)).
#[derive(Clone, Debug, Default)]
pub struct MemoryUse {
    bytes: Arc<AtomicUsize>,
}

impl MemoryUse {
    /// The bytes the compiler holds now: what it asked the system for, for
    /// code and data, and has not given back. Zero before it compiles
    /// anything and after it is freed.
    pub fn bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// The system's memory for a compiler, counting what is handed out into a
/// [`MemoryUse`].
pub(crate) struct CountedMemory {
    system: SystemMemoryProvider,
    in_use: MemoryUse,
}

impl CountedMemory {
    /// The system's memory, counted into `in_use`.
    pub(crate) fn new(in_use: MemoryUse) -> Self {
        Self {
            system: SystemMemoryProvider::new(),
            in_use,
        }
    }
}

impl JITMemoryProvider for CountedMemory {
    fn allocate(&mut self, size: usize, align: u64, kind: JITMemoryKind) -> io::Result<*mut u8> {
        let memory = self.system.allocate(size, align, kind)?;
        self.in_use.bytes.fetch_add(size, Ordering::Relaxed);
        Ok(memory)
    }

    unsafe fn free_memory(&mut self) {
        // SAFETY: the caller's guarantee is the system provider's requirement.
        unsafe { self.system.free_memory() };
        self.in_use.bytes.store(0, Ordering::Relaxed);
    }

    fn finalize(&mut self, branch_protection: BranchProtection) -> ModuleResult<()> {
        self.system.finalize(branch_protection)
    }
}
