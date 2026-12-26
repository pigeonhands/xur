//! `std::mem`: sizes, alignment and byte-level conversion of structs.

#[cfg(feature = "mem-native")]
mod view;

#[cfg(feature = "mem-native")]
use facet::Facet;
use xur_runtime::registry::RawSig;
#[cfg(feature = "mem-scan")]
use xur_runtime::registry::XurType;
use xur_runtime::{BuiltinType, Context, Registry, RunResult, RuntimeError, TypeDesc, Value, lock};
#[cfg(feature = "mem-native")]
use xur_runtime::{ForeignPtr, Raise, XurBytes, XurPtr};

use crate::reflect::layout::type_arg_layout;

/// A recoverable memory error: an OS allocation/free/protect operation failed.
/// Match it as `Err(mem::Error::Os(msg))`.
#[cfg(feature = "mem-native")]
#[derive(Clone, Facet)]
#[repr(C)]
pub enum Error {
    Os(String),
}

#[cfg(feature = "mem-native")]
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Os(m) => f.write_str(m),
        }
    }
}

pub(crate) fn register(registry: &Registry) {
    registry
        .module("std::mem")
        .raw_function_sig(
            "size_of",
            RawSig::new().returns(TypeDesc::of::<i64>()),
            |cx, args| {
                let layout = type_arg_layout(cx, args, "size_of")?;
                Ok(Value::int(layout.size() as i64))
            },
        )
        .raw_function_sig(
            "align_of",
            RawSig::new().returns(TypeDesc::of::<i64>()),
            |cx, args| {
                let layout = type_arg_layout(cx, args, "align_of")?;
                Ok(Value::int(layout.align() as i64))
            },
        )
        .raw_function_sig(
            "from_bytes",
            RawSig::new()
                .param("data", TypeDesc::BYTES)
                .returns(TypeDesc::T),
            |cx, args| {
                let [Value::Bytes(data)] = args else {
                    return Err(RuntimeError::new(
                        "`from_bytes` takes bytes: `from_bytes::<T>(data)`",
                    ));
                };
                let layout = type_arg_layout(cx, &[], "from_bytes")?;
                layout.read(&lock(data), 0)
            },
        )
        .raw_function_sig(
            "size_of_val",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<i64>()),
            |cx, args| {
                let [Value::Adt(adt)] = args else {
                    return Err(RuntimeError::new("`size_of_val` takes a struct"));
                };
                Ok(Value::int(cx.struct_layout(adt.ctor)?.size() as i64))
            },
        )
        .raw_function_sig(
            "to_bytes",
            RawSig::new()
                .param("value", TypeDesc::ANY)
                .returns(TypeDesc::of::<Vec<u8>>()),
            struct_to_bytes,
        );
    #[cfg(feature = "mem-native")]
    register_native(registry);
    register_struct_methods(registry);
}

/// Raw access to the process's memory: page allocation, protection, and
/// reads, writes and scans at arbitrary addresses.
#[cfg(feature = "mem-native")]
fn register_native(registry: &Registry) {
    registry.allow_memory_access();
    registry.module("std::mem").ty::<Error>();
    let mut mem = registry.module("std::mem");
    view::register(&mut mem);
    let protection = mem.repr_enum_type("Protection", &[("Read", 1), ("Write", 2), ("Execute", 4)]);
    mem
        // Ok is XurPtr (not Facet), so Result<XurPtr, _> isn't convertible; a rare
        // OS allocation failure raises (with the system message).
        .named_function("alloc_page", &["size"], |size: usize| -> Raise<XurPtr> {
            Raise(
                platform::alloc_rw(size)
                    .map(|a| XurPtr(a as u64))
                    .map_err(RuntimeError::new),
            )
        })
        .raw_function_sig(
            "protect",
            RawSig::new()
                .param("addr", TypeDesc::PTR)
                .param("size", TypeDesc::of::<usize>())
                .param(
                    "mode",
                    TypeDesc::union([
                        TypeDesc::Native(protection),
                        TypeDesc::of::<i64>(),
                        TypeDesc::STR,
                    ]),
                ),
            protect_page,
        )
        .named_function(
            "write_bytes",
            &["addr", "data"],
            |addr: XurPtr, data: XurBytes| {
                let data = lock(&data.0);
                let dest = addr.0 as usize as *mut u8;
                // SAFETY: the script vouches that `data.len()` bytes at `addr` are
                // writable, as for every raw write; the source is a live buffer held
                // locked for the copy, and the two cannot overlap unless the script
                // passed the buffer's own address, which it has no way to learn.
                unsafe {
                    std::ptr::copy_nonoverlapping(data.as_ptr(), dest, data.len());
                }
            },
        )
        .named_function(
            "free_page",
            &["addr", "size"],
            |addr: XurPtr, size: usize| -> Result<(), Error> {
                platform::free(addr.0 as usize, size).map_err(Error::Os)
            },
        )
        .named_function(
            "read_bytes",
            &["addr", "len"],
            |addr: XurPtr, len: usize| -> Raise<Vec<u8>> {
                let src = addr.0 as usize as *const u8;
                let mut buf = Vec::new();
                if buf.try_reserve_exact(len).is_err() {
                    return Raise(Err(RuntimeError::new(format!(
                        "read_bytes: cannot allocate {len} bytes"
                    ))));
                }
                // SAFETY: the script vouches that `len` bytes at `addr` are
                // readable, as for every raw read; `buf` has room for `len`
                // bytes, all of which the copy initialises.
                unsafe {
                    std::ptr::copy_nonoverlapping(src, buf.as_mut_ptr(), len);
                    buf.set_len(len);
                }
                Raise(Ok(buf))
            },
        );
    #[cfg(feature = "mem-scan")]
    registry
        .module("std::mem")
        .raw_function_sig(
            "scan",
            scan_sig().returns(TypeDesc::option(TypeDesc::union([
                TypeDesc::PTR,
                TypeDesc::of::<i64>(),
            ]))),
            scan_first,
        )
        .raw_function_sig(
            "scan_all",
            scan_sig()
                .returns(TypeDesc::list(TypeDesc::union([
                    TypeDesc::PTR,
                    TypeDesc::of::<i64>(),
                ])))
                .lsp(XurType::LIST),
            scan_all,
        );
}

fn register_struct_methods(registry: &Registry) {
    registry
        .builtin(BuiltinType::Struct)
        .raw_method_sig(
            "to_bytes",
            RawSig::new().returns(TypeDesc::of::<Vec<u8>>()),
            struct_to_bytes,
        )
        .raw_method_sig(
            "byte_size",
            RawSig::new().returns(TypeDesc::of::<i64>()),
            |cx, args| {
                let [Value::Adt(adt)] = args else {
                    return Err(RuntimeError::new("`byte_size` takes no arguments"));
                };
                Ok(Value::int(cx.struct_layout(adt.ctor)?.size() as i64))
            },
        )
        .raw_method_sig(
            "to_str",
            RawSig::new().returns(TypeDesc::of::<String>()),
            |cx, args| {
                let [Value::Adt(adt)] = args else {
                    return Err(RuntimeError::new("`to_str` takes no arguments"));
                };
                match cx.def_name(adt.ctor) {
                    Some(name) => Ok(Value::str(&name)),
                    None => Err(RuntimeError::new("cannot determine name of this value")),
                }
            },
        );
}

#[cfg(feature = "mem-native")]
fn protect_page(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let (addr, size, prot) = match args {
        [Value::Ptr(a), Value::Int(s), Value::Str(mode)] => (
            a.address,
            s.to_usize()
                .ok_or_else(|| RuntimeError::new("invalid size"))?,
            mode_to_prot(mode)?,
        ),
        [Value::Ptr(a), Value::Int(s), Value::Int(flags)] => (
            a.address,
            s.to_usize()
                .ok_or_else(|| RuntimeError::new("invalid size"))?,
            flags
                .to_i64()
                .ok_or_else(|| RuntimeError::new("flags out of range"))? as i32,
        ),
        [Value::Ptr(a), Value::Int(s), Value::Adt(adt)] => {
            let v = cx
                .repr_value(adt.ctor)
                .ok_or_else(|| RuntimeError::new("expected a Protection enum value"))?;
            (
                a.address,
                s.to_usize()
                    .ok_or_else(|| RuntimeError::new("invalid size"))?,
                v as i32,
            )
        }
        [Value::ForeignPtr(_), ..] => return Err(ForeignPtr::not_here()),
        _ => {
            return Err(RuntimeError::new(
                "`protect` takes (ptr, size, mode) where mode is a Protection flag or string",
            ));
        }
    };
    platform::protect(addr as usize, size, prot).map_err(RuntimeError::new)?;
    Ok(Value::Unit)
}

#[cfg(feature = "mem-native")]
fn mode_to_prot(mode: &str) -> RunResult<i32> {
    match mode {
        "r" => Ok(1),
        "rw" => Ok(1 | 2),
        "rx" => Ok(1 | 4),
        "rwx" => Ok(1 | 2 | 4),
        _ => Err(RuntimeError::new(format!(
            "unknown protection mode `{mode}`"
        ))),
    }
}

#[cfg(all(feature = "mem-native", unix))]
mod platform {
    use std::ffi::c_void;

    pub fn alloc_rw(size: usize) -> Result<usize, String> {
        // SAFETY: a fresh anonymous mapping of `size` bytes at an address the OS
        // picks; no existing memory is touched.
        let addr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANONYMOUS | libc::MAP_PRIVATE,
                -1,
                0,
            )
        };
        if addr == libc::MAP_FAILED {
            Err(format!("mmap failed: {}", std::io::Error::last_os_error()))
        } else {
            Ok(addr as usize)
        }
    }

    pub fn protect(addr: usize, size: usize, flags: i32) -> Result<(), String> {
        let mut prot = 0;
        if flags & 1 != 0 {
            prot |= libc::PROT_READ;
        }
        if flags & 2 != 0 {
            prot |= libc::PROT_WRITE;
        }
        if flags & 4 != 0 {
            prot |= libc::PROT_EXEC;
        }
        // SAFETY: changes the protection of pages the script names; the OS
        // rejects a range that is not mapped.
        let ret = unsafe { libc::mprotect(addr as *mut c_void, size, prot) };
        if ret != 0 {
            Err(format!(
                "mprotect failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    pub fn free(addr: usize, size: usize) -> Result<(), String> {
        // SAFETY: releases the mapping the script names; the OS rejects a range
        // that is not one. Using the pages afterwards is the script's error.
        let ret = unsafe { libc::munmap(addr as *mut c_void, size) };
        if ret != 0 {
            Err(format!(
                "munmap failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

#[cfg(all(feature = "mem-native", windows))]
mod platform {
    pub fn alloc_rw(size: usize) -> Result<usize, String> {
        use windows_sys::Win32::System::Memory::*;
        // SAFETY: a fresh anonymous mapping of `size` bytes at an address the OS
        // picks; no existing memory is touched.
        let addr = unsafe {
            VirtualAlloc(
                std::ptr::null(),
                size,
                MEM_COMMIT | MEM_RESERVE,
                PAGE_READWRITE,
            )
        };
        if addr.is_null() {
            Err(format!(
                "VirtualAlloc failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(addr as usize)
        }
    }

    pub fn protect(addr: usize, size: usize, flags: i32) -> Result<(), String> {
        use windows_sys::Win32::System::Memory::*;
        let prot = match (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0) {
            (true, false, false) => PAGE_READONLY,
            (true, true, false) => PAGE_READWRITE,
            (true, false, true) => PAGE_EXECUTE_READ,
            (true, true, true) => PAGE_EXECUTE_READWRITE,
            (false, false, true) => PAGE_EXECUTE,
            _ => return Err(format!("unsupported protection flags {flags}")),
        };
        let mut old = 0u32;
        // SAFETY: changes the protection of pages the script names; the OS
        // rejects a range that is not mapped.
        let ret = unsafe { VirtualProtect(addr as *const _, size, prot, &mut old) };
        if ret == 0 {
            Err(format!(
                "VirtualProtect failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }

    pub fn free(addr: usize, _size: usize) -> Result<(), String> {
        use windows_sys::Win32::System::Memory::*;
        // SAFETY: releases the mapping the script names; the OS rejects a range
        // that is not one. Using the pages afterwards is the script's error.
        let ret = unsafe { VirtualFree(addr as *mut _, 0, MEM_RELEASE) };
        if ret == 0 {
            Err(format!(
                "VirtualFree failed: {}",
                std::io::Error::last_os_error()
            ))
        } else {
            Ok(())
        }
    }
}

/// `scan`'s and `scan_all`'s parameters: `(ptr, size, pattern)`, or
/// `(bytes, pattern)` to search a buffer.
#[cfg(feature = "mem-scan")]
/// `(addr: ptr, size: usize, pattern: str)` scans memory;
/// `(data: bytes, pattern: str)` scans a buffer.
fn scan_sig() -> RawSig {
    RawSig::new()
        .param("addr", TypeDesc::union([TypeDesc::PTR, TypeDesc::BYTES]))
        .param(
            "size_or_pattern",
            TypeDesc::union([TypeDesc::of::<usize>(), TypeDesc::STR]),
        )
        .optional("pattern", TypeDesc::STR)
}

/// The length of the memory range a scan covers, or an error for a range no
/// slice can describe: a null base, or one longer than `isize::MAX` or
/// running past the end of the address space.
#[cfg(feature = "mem-scan")]
fn scan_size(base: usize, size: Option<usize>) -> RunResult<usize> {
    if base == 0 {
        return Err(RuntimeError::new("cannot scan from a null pointer"));
    }
    size.filter(|&size| isize::try_from(size).is_ok() && base.checked_add(size).is_some())
        .ok_or_else(|| RuntimeError::new("the size to scan is out of range"))
}

#[cfg(feature = "mem-scan")]
fn parse_pattern(s: &str) -> RunResult<rekit::pattern::Pattern> {
    s.parse::<rekit::pattern::Pattern>()
        .map_err(|e| RuntimeError::new(e.to_string()))
}

/// `mem::scan(ptr, size, pattern)` → Option<ptr>
/// `mem::scan(bytes, pattern)` → Option<int>
#[cfg(feature = "mem-scan")]
fn scan_first(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Ptr(addr), Value::Int(size), Value::Str(pattern)] => {
            let pat = parse_pattern(pattern)?;
            let base = addr.address as usize;
            let size = scan_size(base, size.to_usize())?;
            // SAFETY: `scan_size` ruled out a null base and a range a slice
            // can't describe; that the bytes are readable is the script's
            // claim, as for every raw read.
            let slice = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
            let result = pat
                .find_first(slice)
                .map(|off| Value::ptr((base + off) as u64));
            Ok(crate::option(cx, result))
        }
        [Value::Bytes(data), Value::Str(pattern)] => {
            let pat = parse_pattern(pattern)?;
            let data = lock(data);
            let result = pat.find_first(&data).map(|off| Value::int(off as i64));
            Ok(crate::option(cx, result))
        }
        [Value::ForeignPtr(_), ..] => Err(ForeignPtr::not_here()),
        _ => Err(RuntimeError::new(
            "`scan` takes (ptr, size, pattern) or (bytes, pattern)",
        )),
    }
}

/// `mem::scan_all(ptr, size, pattern)` → [ptr]
/// `mem::scan_all(bytes, pattern)` → [int]
#[cfg(feature = "mem-scan")]
fn scan_all(_cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    match args {
        [Value::Ptr(addr), Value::Int(size), Value::Str(pattern)] => {
            let pat = parse_pattern(pattern)?;
            let base = addr.address as usize;
            let size = scan_size(base, size.to_usize())?;
            // SAFETY: `scan_size` ruled out a null base and a range a slice
            // can't describe; that the bytes are readable is the script's
            // claim, as for every raw read.
            let slice = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
            let results: Vec<Value> = pat
                .find_all(slice)
                .into_iter()
                .map(|off| Value::ptr((base + off) as u64))
                .collect();
            Ok(Value::list(results))
        }
        [Value::Bytes(data), Value::Str(pattern)] => {
            let pat = parse_pattern(pattern)?;
            let data = lock(data);
            let results: Vec<Value> = pat
                .find_all(&data)
                .into_iter()
                .map(|off| Value::int(off as i64))
                .collect();
            Ok(Value::list(results))
        }
        [Value::ForeignPtr(_), ..] => Err(ForeignPtr::not_here()),
        _ => Err(RuntimeError::new(
            "`scan_all` takes (ptr, size, pattern) or (bytes, pattern)",
        )),
    }
}

fn struct_to_bytes(cx: &mut dyn Context, args: &[Value]) -> RunResult<Value> {
    let [value @ Value::Adt(adt)] = args else {
        return Err(RuntimeError::new("`to_bytes` takes a struct"));
    };
    let layout = cx.struct_layout(adt.ctor)?;
    let mut buffer = vec![0; layout.size()];
    layout.write(cx, &mut buffer, 0, value)?;
    Ok(Value::bytes(buffer))
}

#[cfg(all(test, feature = "mem-scan"))]
mod tests {
    use super::scan_size;

    #[test]
    fn a_scan_range_must_be_one_a_slice_can_describe() {
        assert_eq!(scan_size(0x1000, Some(16)).ok(), Some(16));
        assert!(scan_size(0, Some(16)).is_err());
        assert!(scan_size(0x1000, None).is_err());
        assert!(scan_size(0x1000, Some(usize::MAX)).is_err());
        assert!(scan_size(0x1000, Some(isize::MAX as usize + 1)).is_err());
        assert!(scan_size(usize::MAX - 4, Some(16)).is_err());
    }
}
