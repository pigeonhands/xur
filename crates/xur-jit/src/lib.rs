//! A JIT compiler for Xur bytecode, using Cranelift. **Not implemented
//! yet**: [`Jit::compile`] always reports that it can't compile a function,
//! and the interpreter runs everything.
//!
//! The bytecode was designed for this. A [`Function`] is already a
//! control-flow graph of basic blocks over virtual registers, which is how
//! Cranelift's IR is shaped, so compiling one is mostly a translation:
//!
//! - each bytecode block becomes a Cranelift block, and each register a
//!   Cranelift variable (`cranelift_frontend` builds the SSA form);
//! - registers hold dynamically typed values, so compiled code works on a
//!   tagged representation and calls back into the runtime for anything
//!   but the common cases (integer and float arithmetic, comparisons,
//!   branches, calls between compiled functions);
//! - the `check` instructions that enforce written types are what tell the
//!   compiler a register's type, so code after them can be specialised.
//!
//! The VM would compile functions once they are called often enough and
//! fall back to interpreting whatever the JIT doesn't support.

use cranelift_jit::{JITBuilder, JITModule};
use thiserror::Error;
use xur_bytecode::Function;

#[derive(Debug, Error)]
pub enum JitError {
    #[error("the JIT can't compile `{0}` yet")]
    Unsupported(String),
    #[error("couldn't set up the JIT for this machine: {0}")]
    Setup(String),
}

/// The ABI of a JIT-compiled function. The pointers are opaque (`*mut u8`)
/// because this crate can't name the VM's types: the VM passes its `Interp`,
/// the call `Frame`, and an out-slot for the `RunResult<Value>` (which the
/// compiled code fills via runtime helpers before returning).
pub type JitEntry = unsafe extern "C" fn(interp: *mut u8, frame: *mut u8, out: *mut u8);

/// Machine code for one function, plus the entry point to call it. The code
/// lives in the owning [`Jit`]'s module, so a `CompiledFn` is valid only while
/// that `Jit` is alive.
pub struct CompiledFn {
    entry: JitEntry,
}

impl CompiledFn {
    /// Wraps a raw entry point. The caller guarantees it points at code with
    /// the [`JitEntry`] ABI that stays alive as long as this `CompiledFn`.
    pub fn from_entry(entry: JitEntry) -> Self {
        Self { entry }
    }

    /// The entry point to invoke this compiled function.
    pub fn entry(&self) -> JitEntry {
        self.entry
    }
}

/// Compiles bytecode functions to machine code for the host.
pub struct Jit {
    _module: JITModule,
}

impl Jit {
    /// Prepares to compile for the machine this is running on.
    pub fn new() -> Result<Self, JitError> {
        let builder = JITBuilder::new(cranelift_module::default_libcall_names())
            .map_err(|error| JitError::Setup(error.to_string()))?;
        Ok(Self {
            _module: JITModule::new(builder),
        })
    }

    /// Compiles `function` to machine code. Not implemented yet.
    pub fn compile(&mut self, function: &Function) -> Result<CompiledFn, JitError> {
        Err(JitError::Unsupported(function.name.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sets_up_for_the_host_but_compiles_nothing_yet() {
        let mut jit = Jit::new().expect("the host is supported by Cranelift");
        let function = Function {
            name: "f".to_owned(),
            module: xur_resolve::ModuleIdx(0),
            captures: 0,
            params: 0,
            registers: 0,
            impl_type_param_count: 0,
            type_params: Vec::new(),
            type_param_required: Vec::new(),
            param_type_params: Vec::new(),
            param_names: Vec::new(),
            param_types: Vec::new(),
            ret_type: None,
            decorators: Vec::new(),
            jit: xur_bytecode::JitPolicy::Interpret,
            blocks: Vec::new(),
            closures: Vec::new(),
            span: xur_span::Span::default(),
        };
        assert_eq!(
            jit.compile(&function).err().map(|e| e.to_string()),
            Some("the JIT can't compile `f` yet".to_owned())
        );
    }
}
