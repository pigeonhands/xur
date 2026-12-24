//! Rust types for the built-in attributes parsed by the registry attribute
//! system (see `registry::attribute`). Each is registered with
//! `register_attribute::<T>(name, kind)` and read back by a consumer via
//! `resolutions.attribute::<T>(target, name)`.

use facet::Facet;

/// `#[jit(always | never | eager)]` — a function's JIT policy. The attribute
/// being absent means interpret (the default), so there is no `Interpret`
/// variant.
#[derive(Facet, Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum JitLevel {
    /// Compile on first call, then run native code.
    Always,
    /// Never compile; always interpret.
    Never,
    /// Compile before the function is first called.
    Eager,
}

/// `#![disable_jit]` — an inner (module) attribute on the entrypoint file that
/// turns the JIT off for the whole program: no function is ever compiled, even
/// one marked `#[jit(always|eager)]`, and even in imported modules. A marker
/// with no arguments; only its presence matters.
#[derive(Facet, Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisableJit;

/// `#![disable_auto_jit]` — an inner (module) attribute on the entrypoint file
/// that turns off only the adaptive hotpath detection (as `XUR_JIT=off` does),
/// leaving an explicit `#[jit(always|eager)]` free to compile. A marker with no
/// arguments; only its presence matters.
#[derive(Facet, Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisableAutoJit;

/// `#![dynamic_typing]` — an inner (module) attribute that lets the variables
/// of its file without a written type hold a value of another type than their
/// first. It says nothing of the files that one imports. A marker with no
/// arguments; only its presence matters.
#[derive(Facet, Debug, Clone, Copy, PartialEq, Eq)]
pub struct DynamicTyping;
