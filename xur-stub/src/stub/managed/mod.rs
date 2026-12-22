//! xur-specific glue over the backend-agnostic managed-runtime bindings
//! (`std::stub::coreclr` and `std::stub::mono`).
//!
//! The reusable machinery — the readability probe, address reads/writes, the
//! typed [`Field`](hao_runtime::memory::Field), and the `System.String` decode
//! — now lives in [`hao_runtime::memory`]. What stays here is the part that is
//! genuinely xur-specific: the shared `RUNTIME` handle, argument marshalling
//! from script [`Value`]s, native-call trampolines, and the script-facing
//! [`Error`]. The raw read/write helpers below are thin adapters that delegate
//! to `hao_runtime::memory` and widen to xur's `i64`/`f64` script types.

pub(crate) mod method_ptr;
pub(crate) mod object;

use std::sync::OnceLock;

use xur_runtime::registry::RawSig;
use xur_runtime::{RuntimeError, TypeDesc, Value};

/// The attached managed runtime (CoreCLR or Mono). A process hosts one managed
/// runtime, so a single cell serves both frontends; whichever attaches first
/// (`godot::init` for CoreCLR, `mono::attach` for Mono) sets it.
pub(crate) static RUNTIME: OnceLock<hao_runtime::Runtime> = OnceLock::new();

/// The backend of the attached runtime, defaulting to CoreCLR layout when none
/// is attached yet (only reached by string decode, which needs a layout).
fn backend() -> hao_runtime::Backend {
    RUNTIME
        .get()
        .map(|r| r.backend())
        .unwrap_or(hao_runtime::Backend::CoreClr)
}

/// Adapts a [`hao_runtime::Error`] from the memory layer to the script-facing
/// [`Error::Memory`].
fn to_mem(e: hao_runtime::Error) -> Error {
    Error::Memory(e.to_string())
}

// ---------------------------------------------------------------------------
// Shared error
// ---------------------------------------------------------------------------

/// A recoverable managed-runtime error. Each frontend registers it under its
/// own module name (`coreclr::Error` / `mono::Error`).
#[derive(Clone, facet::Facet)]
#[repr(C)]
pub enum Error {
    /// No managed runtime is attached.
    NotInitialized,
    /// A null MethodPtr, or a JIT resolution that returned null.
    NullPointer,
    /// An operation is only supported on x86_64.
    Unsupported,
    /// An underlying runtime operation failed, with its message.
    Clr(String),
    /// A memory access failed (unreadable address), with its message.
    Memory(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotInitialized => f.write_str("managed runtime not initialized"),
            Error::NullPointer => f.write_str("null pointer"),
            Error::Unsupported => f.write_str("only supported on x86_64"),
            Error::Clr(m) | Error::Memory(m) => f.write_str(m),
        }
    }
}

// ---------------------------------------------------------------------------
// Frontend hooks: the distinctly-named object / method-pointer types
// ---------------------------------------------------------------------------

/// Implemented by each frontend's managed-object type (`coreclr::ManagedObject`,
/// `mono::Object`): a thin wrapper over an address, so the shared marshalling
/// helper can read it regardless of which frontend owns the type.
pub(crate) trait ObjAddr: Copy {
    fn addr(&self) -> usize;

    /// The object at `address` (null for 0).
    fn at(address: usize) -> Self;
}

/// Implemented by each frontend's method-pointer type (`coreclr::MethodPtr`,
/// `mono::MethodPtr`): a thin wrapper over a native code address.
pub(crate) trait PtrVal: Copy {
    fn ptr(&self) -> usize;
}

// ---------------------------------------------------------------------------
// Calling helpers
// ---------------------------------------------------------------------------

/// Marshals script values into the integer argument slots of a native call.
/// Object arguments (type `O`) pass their address; a validated `check_readable`
/// guards non-null object pointers.
pub(crate) fn marshal_int_args<O: ObjAddr + facet::Facet<'static>>(
    args: &[Value],
) -> Result<Vec<u64>, RuntimeError> {
    let mut out = Vec::with_capacity(args.len());
    for v in args {
        match v {
            Value::Int(i) => out.push(i.to_i128() as u64),
            Value::Bool(b) => out.push(*b as u64),
            Value::Float(f) => out.push(f.as_f64() as u64),
            Value::Native(n) => {
                #[cfg(feature = "xur-decimal")]
                if let Some(regs) = n.with(|d: &xur_std::decimal::XurDecimal| d.to_dotnet_regs()) {
                    out.extend_from_slice(&regs);
                    continue;
                }
                let addr = n.with(|o: &O| o.addr() as u64).unwrap_or(0);
                if addr != 0 {
                    hao_runtime::memory::check_readable(addr as usize, 8)
                        .map_err(|e| RuntimeError::new(format!("call arg: {e}")))?;
                }
                out.push(addr);
            }
            Value::Unit => out.push(0),
            _ => return Err(RuntimeError::new("unsupported argument type for call")),
        }
    }
    Ok(out)
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn safe_call_native(_ptr: usize, _args: &[u64]) -> Result<u64, RuntimeError> {
    Err(RuntimeError::new("calls are only supported on x86_64"))
}

#[cfg(not(target_arch = "x86_64"))]
pub(crate) fn safe_call_native_float(_ptr: usize, _args: &[u64]) -> Result<f64, RuntimeError> {
    Err(RuntimeError::new("calls are only supported on x86_64"))
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn safe_call_native(ptr: usize, args: &[u64]) -> Result<u64, RuntimeError> {
    // Route through the runtime's exception-safe invoke so a managed exception
    // the target throws comes back as an error instead of aborting the game.
    // `try_call_integers` picks the path by the calling thread's GC mode: the
    // UCO invoke helper when preemptive (the egui/render thread), the direct
    // Hao.Loader::CoopInvokeI64 twin when cooperative (the _Process pump, which
    // runs inside the game's managed `_Process`). Both catch the throw. The twin
    // is warmed once at init (see godot::init). Keeping this on the same mode
    // flag as the Godot bindings is what stops a thread mixing direct and UCO
    // calls (which fatal-errors).
    let rt = RUNTIME
        .get()
        .ok_or_else(|| RuntimeError::new("CoreCLR runtime not initialized"))?;
    // SAFETY: the script vouches that `ptr` is a native-callable managed
    // method taking `args.len()` integer or pointer arguments, and that
    // `args` are valid for it.
    unsafe { rt.try_call_integers(ptr, args) }.map_err(|e| RuntimeError::new(e.to_string()))
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn safe_call_native_float(ptr: usize, args: &[u64]) -> Result<f64, RuntimeError> {
    let rt = RUNTIME
        .get()
        .ok_or_else(|| RuntimeError::new("CoreCLR runtime not initialized"))?;
    // SAFETY: the script vouches that `ptr` is a native-callable managed
    // method returning a float and taking `args.len()` integer or pointer
    // arguments, and that `args` are valid for it.
    unsafe { rt.try_call_f64(ptr, args) }.map_err(|e| RuntimeError::new(e.to_string()))
}

/// Calls a void method whose arguments are `int_args` (integer/pointer slots,
/// e.g. a leading `this`) followed by a single trailing `f32` placed in the
/// first SSE register — the shape of a float property setter such as
/// `set_timeScale(float)` or `set_attackSpeed(float)`. The integer-only
/// [`call_native`] trampolines route everything through GPRs and so cannot pass
/// a float argument at all; the typed [`CallArgs`] tuples give `f32` its proper
/// xmm register.
#[cfg(target_arch = "x86_64")]
pub(crate) fn safe_call_native_void_f32(
    ptr: usize,
    int_args: &[u64],
    value: f32,
) -> Result<(), RuntimeError> {
    use hao_runtime::CallArgs;
    unsafe {
        match int_args.len() {
            0 => (value,).call::<()>(ptr),
            1 => (int_args[0], value).call::<()>(ptr),
            2 => (int_args[0], int_args[1], value).call::<()>(ptr),
            3 => (int_args[0], int_args[1], int_args[2], value).call::<()>(ptr),
            _ => {
                return Err(RuntimeError::new(
                    "call_void_f: at most 3 leading integer arguments are supported",
                ));
            }
        }
    }
    Ok(())
}

/// The types a `MethodPtr` call takes as arguments, each passed as 64-bit
/// integers (see [`marshal_int_args`]); `O` is the frontend's object type.
pub(crate) fn call_argument_types<O: facet::Facet<'static>>() -> TypeDesc {
    TypeDesc::union([
        TypeDesc::of::<i64>(),
        TypeDesc::of::<bool>(),
        TypeDesc::of::<f64>(),
        TypeDesc::of::<O>(),
        #[cfg(feature = "xur-decimal")]
        TypeDesc::of::<xur_std::decimal::XurDecimal>(),
        TypeDesc::UNIT,
    ])
}

/// A `MethodPtr` call signature: its arguments (see
/// [`call_argument_types`]) and what the result is read as.
pub(crate) fn call_sig<O: facet::Facet<'static>>(ret: impl Into<TypeDesc>) -> RawSig {
    RawSig::new()
        .rest("args", call_argument_types::<O>())
        .returns(ret)
}

/// Extracts a method-pointer receiver of type `P` from the self argument,
/// erroring on a wrong type or a null pointer.
pub(crate) fn extract_ptr<P: PtrVal + facet::Facet<'static>>(
    val: &Value,
) -> Result<P, RuntimeError> {
    let Value::Native(obj) = val else {
        return Err(RuntimeError::new("expected a MethodPtr"));
    };
    let ptr = obj
        .with(|p: &P| *p)
        .ok_or_else(|| RuntimeError::new("expected a MethodPtr"))?;
    if ptr.ptr() == 0 {
        return Err(RuntimeError::new("null MethodPtr"));
    }
    Ok(ptr)
}

// ---------------------------------------------------------------------------
// Address read/write — thin adapters over `hao_runtime::memory`
// ---------------------------------------------------------------------------
//
// SAFETY (all of the below): each address is derived from a live managed
// object and a field offset the caller resolved; the raw read/write is the
// game-memory access this RE layer exists to expose. hao made these primitives
// `unsafe` to mark that the address is unchecked, which these adapters carry.

/// Reads a managed `System.String`, choosing its layout from the live backend.
pub(crate) fn read_managed_string(addr: usize) -> Result<String, String> {
    unsafe { hao_runtime::memory::read_managed_string(addr, backend()) }.map_err(|e| e.to_string())
}

pub(crate) fn read_i64_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    unsafe { hao_runtime::memory::read_at::<i64>(addr) }.map_err(to_mem)
}

pub(crate) fn read_i32_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    Ok(unsafe { hao_runtime::memory::read_at::<i32>(addr) }.map_err(to_mem)? as i64)
}

pub(crate) fn read_u8_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    Ok(unsafe { hao_runtime::memory::read_at::<u8>(addr) }.map_err(to_mem)? as i64)
}

pub(crate) fn write_i32_at(base: usize, offset: i64, value: i64) -> Result<(), Error> {
    let addr = (base as isize + offset as isize) as usize;
    unsafe { hao_runtime::memory::write_at::<i32>(addr, value as i32) }.map_err(to_mem)
}

/// Reads a 32-bit IEEE-754 float field, widened to `f64` for the script side.
pub(crate) fn read_f32_at(base: usize, offset: i64) -> Result<f64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    Ok(unsafe { hao_runtime::memory::read_at::<f32>(addr) }.map_err(to_mem)? as f64)
}

/// Writes an `f64` into a 32-bit float field (narrowing to `f32`).
pub(crate) fn write_f32_at(base: usize, offset: i64, value: f64) -> Result<(), Error> {
    let addr = (base as isize + offset as isize) as usize;
    unsafe { hao_runtime::memory::write_at::<f32>(addr, value as f32) }.map_err(to_mem)
}

/// Reads a pointer at `base + offset`. Returns the raw `usize` so the caller can
/// wrap it in its own object type.
pub(crate) fn deref_at(base: usize, offset: i64) -> Result<usize, RuntimeError> {
    unsafe { hao_runtime::memory::deref_at(base, offset) }
        .map_err(|e| RuntimeError::new(format!("deref: {e}")))
}

pub(crate) fn read_bytes_at(base: usize, offset: i64, count: i64) -> Result<Vec<u8>, Error> {
    unsafe { hao_runtime::memory::read_bytes_at(base, offset, count.max(0) as usize) }
        .map_err(to_mem)
}
