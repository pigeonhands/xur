//! Backend-agnostic machinery shared by the managed-runtime bindings
//! (`std::stub::coreclr` and `std::stub::mono`).
//!
//! Both bindings expose the same shape — a `Runtime` handle that resolves
//! methods, a `MethodPtr` you can call or hook, and a managed `Object` you can
//! read/write by offset — but they attach to different runtimes and name their
//! types in their own modules. The logic that does not differ by backend lives
//! here: the shared `RUNTIME` handle, pointer validation, argument marshalling,
//! native calls, the managed `System.String` decode (which only differs by
//! object layout, chosen from the live backend), and small raw read/write
//! helpers. Each frontend owns thin, distinctly-named types whose method
//! closures delegate here (see [`ObjAddr`] / [`PtrVal`]).

use std::sync::OnceLock;

use xur_runtime::registry::RawSig;
use xur_runtime::{RuntimeError, TypeDesc, Value};

/// The attached managed runtime (CoreCLR or Mono). A process hosts one managed
/// runtime, so a single cell serves both frontends; whichever attaches first
/// (`godot::init` for CoreCLR, `mono::attach` for Mono) sets it.
pub(crate) static RUNTIME: OnceLock<hao_runtime::Runtime> = OnceLock::new();

// ---------------------------------------------------------------------------
// Memory probe — validate pointers before dereferencing
// ---------------------------------------------------------------------------

#[cfg(unix)]
static PROBE_FD: OnceLock<i32> = OnceLock::new();

#[cfg(unix)]
pub(crate) fn init_probe() {
    let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_WRONLY) };
    if fd >= 0 {
        PROBE_FD.set(fd).ok();
    }
}

#[cfg(not(unix))]
pub(crate) fn init_probe() {}

// On non-unix the `/dev/null` write-probe is compiled out, leaving only the
// low-address guard; the trailing `true` then reads as a `needless_bool`.
#[cfg_attr(not(unix), allow(unused_variables, clippy::needless_bool))]
fn probe_readable(addr: usize, len: usize) -> bool {
    if addr < 0x1000 {
        return false;
    }
    #[cfg(unix)]
    {
        if let Some(&fd) = PROBE_FD.get() {
            return unsafe { libc::write(fd, addr as *const libc::c_void, len) } == len as isize;
        }
    }
    true
}

/// Validates that `len` bytes at `addr` are readable, returning a descriptive
/// error otherwise (a null pointer, or a stale/unmapped address).
pub(crate) fn check_readable(addr: usize, len: usize) -> Result<(), String> {
    if addr == 0 {
        return Err("null pointer".into());
    }
    if !probe_readable(addr, len) {
        return Err(format!("stale reference at 0x{addr:x} ({len} bytes)"));
    }
    Ok(())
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
                    check_readable(addr as usize, 8)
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

#[cfg(target_arch = "x86_64")]
use hao_runtime::jit::{call_native, call_native_float};

#[cfg(target_arch = "x86_64")]
pub(crate) fn safe_call_native(ptr: usize, args: &[u64]) -> Result<u64, RuntimeError> {
    Ok(unsafe { call_native(ptr, args) })
}

#[cfg(target_arch = "x86_64")]
pub(crate) fn safe_call_native_float(ptr: usize, args: &[u64]) -> Result<f64, RuntimeError> {
    Ok(unsafe { call_native_float(ptr, args) })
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

/// A `MethodPtr` call signature: its arguments, each passed as a 64-bit integer
/// (see [`marshal_int_args`]), and what the result is read as.
pub(crate) fn call_sig(ret: impl Into<TypeDesc>) -> RawSig {
    RawSig::new()
        .rest("args", "i64 | bool | f64 | ManagedObject | Decimal | ()")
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
// Managed string decode (layout chosen from the live backend)
// ---------------------------------------------------------------------------

/// Reads a managed `System.String` at `addr` into a Rust `String`. The object
/// layout is picked from the attached backend: CoreCLR stores
/// `[MethodTable:8][length:i32][UTF-16…]`; Mono stores a 16-byte `MonoObject`
/// header then `[length:i32][UTF-16…]`.
pub(crate) fn read_managed_string(addr: usize) -> Result<String, String> {
    if addr == 0 {
        return Err("read_string on null".into());
    }
    let is_mono = matches!(
        RUNTIME.get().map(|r| r.backend()),
        Some(hao_runtime::Backend::Mono)
    );
    let (len_off, chars_off) = if is_mono { (16, 20) } else { (8, 12) };
    check_readable(addr + len_off, 4)?;
    let len = unsafe { std::ptr::read_unaligned((addr + len_off) as *const i32) };
    if len <= 0 || len > 1_000_000 {
        return Ok(String::new());
    }
    let chars_addr = addr + chars_off;
    let byte_len = len as usize * 2;
    check_readable(chars_addr, byte_len)?;
    let slice = unsafe { std::slice::from_raw_parts(chars_addr as *const u16, len as usize) };
    Ok(String::from_utf16_lossy(slice))
}

// ---------------------------------------------------------------------------
// Raw offset read/write helpers (backend-agnostic)
// ---------------------------------------------------------------------------

pub(crate) fn read_i64_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 8).map_err(Error::Memory)?;
    Ok(unsafe { std::ptr::read_unaligned(addr as *const i64) })
}

pub(crate) fn read_i32_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 4).map_err(Error::Memory)?;
    Ok(unsafe { std::ptr::read_unaligned(addr as *const i32) } as i64)
}

pub(crate) fn read_u8_at(base: usize, offset: i64) -> Result<i64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 1).map_err(Error::Memory)?;
    Ok(unsafe { std::ptr::read(addr as *const u8) } as i64)
}

pub(crate) fn write_i32_at(base: usize, offset: i64, value: i64) -> Result<(), Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 4).map_err(Error::Memory)?;
    unsafe { std::ptr::write(addr as *mut i32, value as i32) };
    Ok(())
}

/// Reads a 32-bit IEEE-754 float field, widened to `f64` for the script side
/// (xur's float type). Unity/Mono `R4` fields (`float`) are 4 bytes.
pub(crate) fn read_f32_at(base: usize, offset: i64) -> Result<f64, Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 4).map_err(Error::Memory)?;
    let bits = unsafe { std::ptr::read_unaligned(addr as *const u32) };
    Ok(f32::from_bits(bits) as f64)
}

/// Writes an `f64` into a 32-bit float field (narrowing to `f32`). Pairs with
/// [`read_f32_at`] for Unity/Mono `R4` fields the integer path can't touch.
pub(crate) fn write_f32_at(base: usize, offset: i64, value: f64) -> Result<(), Error> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 4).map_err(Error::Memory)?;
    unsafe { std::ptr::write(addr as *mut f32, value as f32) };
    Ok(())
}

/// Reads a pointer at `base + offset`. Returns the raw `usize` so the caller can
/// wrap it in its own object type.
pub(crate) fn deref_at(base: usize, offset: i64) -> Result<usize, RuntimeError> {
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, 8).map_err(|e| RuntimeError::new(format!("deref: {e}")))?;
    Ok(unsafe { std::ptr::read_unaligned(addr as *const usize) })
}

pub(crate) fn read_bytes_at(base: usize, offset: i64, count: i64) -> Result<Vec<u8>, Error> {
    let n = count.max(0) as usize;
    let addr = (base as isize + offset as isize) as usize;
    check_readable(addr, n.max(1)).map_err(Error::Memory)?;
    Ok(unsafe { std::slice::from_raw_parts(addr as *const u8, n).to_vec() })
}
