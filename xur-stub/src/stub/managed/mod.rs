//! xur-specific glue over the backend-agnostic managed-runtime bindings
//! (`std::stub::coreclr` and `std::stub::mono`).
//!
//! The reusable machinery — the readability probe, address reads/writes, the
//! typed [`Field`](hao_runtime::memory::Field), the `System.String` decode
//! and the GC handles — lives in [`hao_runtime`]. What is here is the part
//! that is xur's own: the shared `RUNTIME` handle, a script's object as a
//! shared GC handle ([`rooted`], freed through [`release`]), reads and
//! writes at the object's address of the moment ([`access`]), calls with
//! script arguments ([`call`]), managed strings made from script text
//! ([`string`]), and the script-facing [`Error`].

pub(crate) mod access;
pub(crate) mod call;
pub(crate) mod held_addresses;
pub(crate) mod hooked_original;
#[cfg(feature = "mono")]
mod invoke_route;
pub(crate) mod method_ptr;
pub(crate) mod object;
pub(crate) mod release;
#[cfg(all(feature = "hao-runtime", target_arch = "x86_64"))]
pub(crate) mod resolve;
pub(crate) mod rooted;
pub(crate) mod string;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// Whether [`warm_try_call`] has prepared this process's runtime.
static WARMED: AtomicBool = AtomicBool::new(false);

/// Prepares the runtime's calls for a thread in cooperative mode (a hook's
/// detour): on CoreCLR it compiles the helpers those calls go through, which
/// can only be done off such a thread. Nothing to do on Mono.
pub(crate) fn warm_try_call() -> Result<(), Error> {
    let runtime = RUNTIME.get().ok_or(Error::NotInitialized)?;
    if WARMED.load(Ordering::Acquire) {
        return Ok(());
    }
    runtime.warm_try_call().map_err(Error::from)?;
    // Best effort: without it a hook's calls still work, and one that passes
    // text says what is missing.
    if let Err(error) = string::warm(runtime) {
        tracing::debug!("managed strings are not ready for a hook's thread: {error}");
    }
    WARMED.store(true, Ordering::Release);
    Ok(())
}

/// Whether the calling thread can call into the runtime now: any thread on
/// Mono; on CoreCLR every thread but one in cooperative mode whose helpers
/// [`warm_try_call`] has not compiled.
pub(crate) fn can_call_the_runtime_here() -> bool {
    RUNTIME
        .get()
        .is_some_and(|runtime| match runtime.backend() {
            hao_runtime::Backend::Mono => true,
            hao_runtime::Backend::CoreClr => {
                !hao_runtime::gc_mode::is_cooperative() || WARMED.load(Ordering::Acquire)
            }
        })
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
#[derive(Clone, Debug, facet::Facet)]
#[repr(C)]
pub enum Error {
    /// No managed runtime is attached.
    NotInitialized,
    /// A null MethodPtr, or a JIT resolution that returned null.
    NullPointer,
    /// An operation is only supported on x86_64.
    Unsupported,
    /// The method's code at this address is hooked already, by a hook that
    /// is still applied.
    AlreadyHooked(usize),
    /// An underlying runtime operation failed, with its message.
    Clr(String),
    /// A memory access failed (unreadable address), with its message.
    Memory(String),
    /// Managed code threw.
    Managed {
        /// The exception type's full name, such as
        /// `System.InvalidOperationException`; empty where it couldn't be
        /// read.
        type_name: String,
        /// The exception's `Message`; empty where it couldn't be read.
        message: String,
    },
}

/// A failure of the runtime layer as scripts see it: a thrown exception
/// keeps its parts, anything else is its message.
impl From<hao_runtime::Error> for Error {
    fn from(error: hao_runtime::Error) -> Self {
        match error {
            hao_runtime::Error::Managed { type_name, message } => {
                Error::Managed { type_name, message }
            }
            // Every other failure, those of later versions of the runtime
            // layer included, has only a message to give.
            other => Error::Clr(other.to_string()),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::AlreadyHooked(address) => {
                crate::stub::native_hook::applied::AlreadyHooked(*address).fmt(f)
            }
            Error::NotInitialized => f.write_str("managed runtime not initialized"),
            Error::NullPointer => f.write_str("null pointer"),
            Error::Unsupported => f.write_str("only supported on x86_64"),
            Error::Clr(m) | Error::Memory(m) => f.write_str(m),
            Error::Managed { type_name, message } => {
                write!(f, "managed exception {type_name}: {message}")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Frontend hooks: the distinctly-named method-pointer types
// ---------------------------------------------------------------------------

/// Implemented by each frontend's method-pointer type (`coreclr::MethodPtr`,
/// `mono::MethodPtr`): a thin wrapper over a native code address.
pub(crate) trait PtrVal: Copy {
    fn ptr(&self) -> usize;
}

// ---------------------------------------------------------------------------
// Calling helpers
// ---------------------------------------------------------------------------

/// The most bytes a script can read in one `read_bytes` call.
pub(crate) const MAX_READ_BYTES: usize = 16 << 20;

/// A script's byte count as a length: negative, or more than
/// [`MAX_READ_BYTES`], is an error.
pub(crate) fn byte_count(count: i64) -> Result<usize, Error> {
    usize::try_from(count)
        .ok()
        .filter(|count| *count <= MAX_READ_BYTES)
        .ok_or_else(|| {
            Error::Memory(format!(
                "cannot read {count} bytes: a read is 0 to {MAX_READ_BYTES} bytes"
            ))
        })
}

/// `base + offset` as an address, or an error if it leaves the address space.
fn offset_address(base: usize, offset: i64) -> Result<usize, Error> {
    isize::try_from(offset)
        .ok()
        .and_then(|offset| base.checked_add_signed(offset))
        .ok_or_else(|| Error::Memory(format!("offset {offset} from {base:#x} is not an address")))
}

/// The types a `MethodPtr` call takes as arguments, each passed as 64-bit
/// integers (see [`call::Arguments`]); `O` is the frontend's object type.
pub(crate) fn call_argument_types<O: facet::Facet<'static>>() -> TypeDesc {
    TypeDesc::union([
        TypeDesc::of::<i64>(),
        TypeDesc::of::<bool>(),
        TypeDesc::of::<f64>(),
        TypeDesc::of::<O>(),
        TypeDesc::STR,
        #[cfg(feature = "xur-decimal")]
        TypeDesc::of::<xur_std::decimal::XurDecimal>(),
        TypeDesc::UNIT,
    ])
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
// An address here is an object's address of the moment plus an offset a
// script gave, so nothing is known about it but what is checked: the
// primitives copy only bytes that are mapped (and, for a write, writable),
// and report anything else as an error. What they can't check is what the
// script vouches for: that the bytes are the field it means, and that the
// game is not writing them at the same instant.

/// Reads a managed `System.String`, choosing its layout from the live backend.
pub(crate) fn read_managed_string(addr: usize) -> Result<String, String> {
    // SAFETY: the length and the characters are copied only where they are
    // readable, the length read is bounded, and any UTF-16 units decode
    // (lossily). The script vouches that the object is a string; on another
    // object this reads that object's bytes as one, nothing more.
    unsafe { hao_runtime::memory::read_managed_string(addr, backend()) }.map_err(|e| e.to_string())
}

pub(crate) fn read_i64_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: the eight bytes are copied only if they are readable, and
    // every bit pattern is an `i64`.
    unsafe { hao_runtime::memory::read_at::<i64>(addr) }.map_err(to_mem)
}

pub(crate) fn read_i32_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: as for `read_i64_at`, for the four bytes of an `i32`.
    Ok(unsafe { hao_runtime::memory::read_at::<i32>(addr) }.map_err(to_mem)? as i64)
}

pub(crate) fn read_u8_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: as for `read_i64_at`, for one byte.
    Ok(unsafe { hao_runtime::memory::read_at::<u8>(addr) }.map_err(to_mem)? as i64)
}

/// Writes `value` to a 32-bit integer field: any value of an `i32` or a
/// `u32` (stored as its bits).
pub(crate) fn write_i32_at(base: usize, offset: i64, value: i64) -> Result<(), Error> {
    let addr = offset_address(base, offset)?;
    let value = i32::try_from(value)
        .or_else(|_| u32::try_from(value).map(|unsigned| unsigned as i32))
        .map_err(|_| Error::Memory(format!("{value} does not fit a 32-bit field")))?;
    // SAFETY: as for `write_i64_at`, for a 32-bit field.
    unsafe { hao_runtime::memory::write_at::<i32>(addr, value) }.map_err(to_mem)
}

/// Writes `value` to a 64-bit integer field.
pub(crate) fn write_i64_at(base: usize, offset: i64, value: i64) -> Result<(), Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: the write is checked to be to writable memory before it is
    // made. The script vouches that a 64-bit value field is there and that
    // the game is not using it at this instant: neither can be checked.
    unsafe { hao_runtime::memory::write_at::<i64>(addr, value) }.map_err(to_mem)
}

/// Writes `value` to a one-byte field: any value of a `u8` or an `i8`
/// (stored as its bits).
pub(crate) fn write_u8_at(base: usize, offset: i64, value: i64) -> Result<(), Error> {
    let addr = offset_address(base, offset)?;
    let value = u8::try_from(value)
        .or_else(|_| i8::try_from(value).map(|signed| signed as u8))
        .map_err(|_| Error::Memory(format!("{value} does not fit a one-byte field")))?;
    // SAFETY: as for `write_i64_at`, for a one-byte field.
    unsafe { hao_runtime::memory::write_at::<u8>(addr, value) }.map_err(to_mem)
}

/// Reads a 32-bit IEEE-754 float field, widened to `f64` for the script side.
#[cfg(feature = "mono")]
pub(crate) fn read_f32_at(base: usize, offset: i64) -> Result<f64, Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: as for `read_i64_at`: every four bytes are an `f32`.
    Ok(unsafe { hao_runtime::memory::read_at::<f32>(addr) }.map_err(to_mem)? as f64)
}

/// Writes an `f64` into a 32-bit float field (narrowing to `f32`).
#[cfg(feature = "mono")]
pub(crate) fn write_f32_at(base: usize, offset: i64, value: f64) -> Result<(), Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: as for `write_i64_at`, for a 32-bit float field.
    unsafe { hao_runtime::memory::write_at::<f32>(addr, value as f32) }.map_err(to_mem)
}

/// Reads the pointer at `base + offset`.
pub(crate) fn deref_at(base: usize, offset: i64) -> Result<usize, Error> {
    let addr = offset_address(base, offset)?;
    // SAFETY: as for `read_i64_at`: the eight bytes are read as an integer,
    // which is all a `usize` is until a caller treats it as an address.
    unsafe { hao_runtime::memory::deref_at(addr, 0) }.map_err(to_mem)
}

/// Reads `count` bytes at `base + offset`, checked to be readable first.
/// A count that is negative or over [`MAX_READ_BYTES`] is an error.
pub(crate) fn read_bytes_at(base: usize, offset: i64, count: i64) -> Result<Vec<u8>, Error> {
    let count = byte_count(count)?;
    let addr = offset_address(base, offset)?;
    // SAFETY: the bytes are copied only if all of them are readable, into a
    // buffer of `count` bytes; any byte is a `u8`.
    unsafe { hao_runtime::memory::read_bytes_at(addr, 0, count) }.map_err(to_mem)
}

/// Whether `count` bytes at `address` can be read.
pub(crate) fn readable(address: usize, count: usize) -> bool {
    hao_runtime::memory::check_readable(address, count).is_ok()
}

#[cfg(all(test, feature = "hao-runtime", target_arch = "x86_64"))]
mod coreclr_tests;
#[cfg(all(test, feature = "hao-runtime", target_arch = "x86_64"))]
mod resolve_tests;
#[cfg(test)]
mod tests;
