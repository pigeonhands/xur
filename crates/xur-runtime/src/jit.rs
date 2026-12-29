//! What the engine's JIT reports to `std::jit` through the [`Context`] trait.
//!
//! These are plain, engine-agnostic types: the runtime crate names no JIT
//! backend, so an embedder with no compiler still links (the `Context`
//! defaults report "no JIT"). A VM that has one fills them in.
//!
//! [`Context`]: crate::Context

use xur_resolve::DefId;

/// The JIT's verdict on one function: whether it would compile to native code,
/// and if not, why. From [`Context::jit_explain`](crate::Context::jit_explain).
#[derive(Debug, Clone)]
pub struct JitVerdict {
    /// The function this verdict is about.
    pub def: DefId,
    /// Its path, such as `math::div`.
    pub name: String,
    /// Whether the JIT would compile it (rather than leave it to the interpreter).
    pub compilable: bool,
    /// Why it isn't compilable, worded as the JIT reports it; `None` when it is.
    pub reason: Option<String>,
}

/// Machine code for a function emitted as a standalone, position-independent
/// blob, from
/// [`Context::jit_emit_standalone`](crate::Context::jit_emit_standalone).
#[derive(Debug, Clone)]
pub struct StandaloneCode {
    /// The raw host machine code, with no relocations: it runs wherever copied.
    pub bytes: Vec<u8>,
    /// The C ABI the code exposes, as text, e.g. `extern "C" fn(i64) -> i64`.
    pub signature: String,
}
