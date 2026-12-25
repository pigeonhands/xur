//! Methods of `bytes`, and `std::bytes` for making them.
//!
//! Integers are read and written at byte offsets in either byte order:
//! `data.read_u32_le(0x3c)`, `data.write_u16_be(4, 0xbeef)`. Methods that
//! change the buffer change it in place.

use facet::Facet;
use xur_runtime::{
    BuiltinType, Raise, Registry, RunResult, RuntimeError, XurBytes, XurStr, lock, with_pair,
};

/// A recoverable bytes error. Match it as `Err(bytes::Error::OutOfRange)` etc.
#[derive(Clone, Copy, Facet)]
#[repr(C)]
pub enum Error {
    /// An offset or range was out of bounds.
    OutOfRange,
    /// The bytes are not valid UTF-8 (`decode`).
    Utf8,
    /// A hex string was malformed (`from_hex`).
    BadHex,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::OutOfRange => "offset or range out of bounds",
            Error::Utf8 => "not valid UTF-8",
            Error::BadHex => "invalid hex string",
        })
    }
}

/// The `N` bytes at `offset`, or an out-of-range error.
fn read_at<const N: usize>(bytes: &[u8], offset: usize) -> RunResult<[u8; N]> {
    bytes
        .get(offset..offset + N)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| out_of_range(offset, N, bytes.len()))
}

fn write_at(bytes: &mut [u8], offset: usize, raw: &[u8]) -> RunResult<()> {
    let len = bytes.len();
    let target = bytes
        .get_mut(offset..offset + raw.len())
        .ok_or_else(|| out_of_range(offset, raw.len(), len))?;
    target.copy_from_slice(raw);
    Ok(())
}

/// Registers the `read_*` and `write_*` methods of a type that holds bytes on
/// `$methods`, given how it reads (`$read::<N>(&holder, offset)`) and writes
/// (`$write(&holder, offset, bytes)`) some.
///
/// Reads return the width they read (read_u32_le -> u32); writes take it,
/// range-checked (an int that doesn't fit is an error, as is a float for an
/// int width).
macro_rules! number_methods {
    ($methods:expr, $holder:ty, $read:ident, $write:ident) => {
        $crate::bytes::number_methods! { @each $methods, $holder, $read, $write;
            u8: "read_u8", "write_u8", from_le_bytes, to_le_bytes;
            i8: "read_i8", "write_i8", from_le_bytes, to_le_bytes;
            u16: "read_u16_le", "write_u16_le", from_le_bytes, to_le_bytes;
            u16: "read_u16_be", "write_u16_be", from_be_bytes, to_be_bytes;
            i16: "read_i16_le", "write_i16_le", from_le_bytes, to_le_bytes;
            i16: "read_i16_be", "write_i16_be", from_be_bytes, to_be_bytes;
            u32: "read_u32_le", "write_u32_le", from_le_bytes, to_le_bytes;
            u32: "read_u32_be", "write_u32_be", from_be_bytes, to_be_bytes;
            i32: "read_i32_le", "write_i32_le", from_le_bytes, to_le_bytes;
            i32: "read_i32_be", "write_i32_be", from_be_bytes, to_be_bytes;
            u64: "read_u64_le", "write_u64_le", from_le_bytes, to_le_bytes;
            u64: "read_u64_be", "write_u64_be", from_be_bytes, to_be_bytes;
            i64: "read_i64_le", "write_i64_le", from_le_bytes, to_le_bytes;
            i64: "read_i64_be", "write_i64_be", from_be_bytes, to_be_bytes;
            f32: "read_f32_le", "write_f32_le", from_le_bytes, to_le_bytes;
            f32: "read_f32_be", "write_f32_be", from_be_bytes, to_be_bytes;
            f64: "read_f64_le", "write_f64_le", from_le_bytes, to_le_bytes;
            f64: "read_f64_be", "write_f64_be", from_be_bytes, to_be_bytes;
        }
    };
    (@each $methods:expr, $holder:ty, $read:ident, $write:ident;
        $($ty:ty: $read_name:literal, $write_name:literal, $from:ident, $to:ident;)*) => {$(
        $methods
            .named_method(
                $read_name,
                &["offset"],
                |bytes: &$holder, offset: usize| -> Raise<$ty> {
                    Raise($read::<{ size_of::<$ty>() }>(bytes, offset).map(<$ty>::$from))
                },
            )
            .named_method(
                $write_name,
                &["offset", "value"],
                |bytes: &$holder, offset: usize, value: $ty| -> Raise<()> {
                    Raise($write(bytes, offset, &value.$to()))
                },
            );
    )*};
}
pub(crate) use number_methods;

fn read_buffer<const N: usize>(bytes: &XurBytes, offset: usize) -> RunResult<[u8; N]> {
    read_at(&lock(&bytes.0), offset)
}

fn write_buffer(bytes: &XurBytes, offset: usize, raw: &[u8]) -> RunResult<()> {
    write_at(&mut lock(&bytes.0), offset, raw)
}

pub(crate) fn register(registry: &Registry) {
    registry.module("std::bytes").ty::<Error>();
    registry
        .module("std::bytes")
        .named_function("zeroed", &["len"], |len: usize| -> Raise<Vec<u8>> {
            let mut bytes = Vec::new();
            Raise(
                bytes
                    .try_reserve_exact(len)
                    .map(|()| {
                        bytes.resize(len, 0);
                        bytes
                    })
                    .map_err(|_| RuntimeError::new(format!("not enough memory for {len} byte(s)"))),
            )
        })
        .named_function("from_list", &["bytes"], |bytes: Vec<u8>| bytes)
        .named_function("from_hex", &["hex"], |hex: XurStr| from_hex(&hex));
    registry
        .builtin(BuiltinType::Str)
        .method("to_bytes", |s: &str| s.as_bytes().to_vec())
        .method("from_hex", |s: &str| from_hex(s));

    let mut methods = registry.builtin(BuiltinType::Bytes);
    methods
        .method("len", |bytes: &[u8]| -> i64 { bytes.len() as i64 })
        .method("is_empty", |bytes: &[u8]| -> bool { bytes.is_empty() })
        .named_method_mut("push", &["byte"], |bytes: &mut Vec<u8>, byte: u8| {
            bytes.push(byte);
        })
        .named_method("extend", &["other"], |bytes: &XurBytes, other: XurBytes| {
            // Copy first: `data.extend(data)` locks the same buffer twice.
            let other = lock(&other.0).clone();
            lock(&bytes.0).extend(other);
        })
        .named_method(
            "find",
            &["needle"],
            |bytes: &XurBytes, needle: XurBytes| -> Option<i64> {
                // with_pair locks once when `data.find(data)` aliases the receiver,
                // twice otherwise — no clone, no double-lock deadlock.
                with_pair(&bytes.0, &needle.0, |hay, needle| {
                    find(hay, needle).map(|at| at as i64)
                })
            },
        )
        .named_method(
            "starts_with",
            &["prefix"],
            |bytes: &XurBytes, prefix: XurBytes| -> bool {
                with_pair(&bytes.0, &prefix.0, |bytes, prefix| {
                    bytes.starts_with(&prefix[..])
                })
            },
        )
        .method("to_hex", |bytes: &[u8]| -> String {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        })
        .method("decode", |bytes: &[u8]| -> Result<String, Error> {
            String::from_utf8(bytes.to_vec()).map_err(|_| Error::Utf8)
        })
        .method("to_list", |bytes: &[u8]| -> Vec<i64> {
            bytes.iter().map(|&b| b as i64).collect()
        })
        .named_method(
            "get",
            &["index"],
            |bytes: &[u8], index: i64| -> Option<i64> {
                usize::try_from(index)
                    .ok()
                    .and_then(|i| bytes.get(i).copied())
                    .map(|b| b as i64)
            },
        )
        .named_method(
            "slice",
            &["start", "end"],
            |bytes: &[u8], start: i64, end: i64| -> Result<Vec<u8>, Error> {
                let s = usize::try_from(start).map_err(|_| Error::OutOfRange)?;
                let e = usize::try_from(end).map_err(|_| Error::OutOfRange)?;
                if s > e || e > bytes.len() {
                    return Err(Error::OutOfRange);
                }
                Ok(bytes[s..e].to_vec())
            },
        );

    number_methods!(methods, XurBytes, read_buffer, write_buffer);
}

/// Parses pairs of hex digits, ignoring whitespace: `"4d 5a"`.
pub(crate) fn from_hex(hex: &str) -> Result<Vec<u8>, Error> {
    let digits: Vec<char> = hex.chars().filter(|c| !c.is_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return Err(Error::BadHex);
    }
    digits
        .chunks(2)
        .map(|pair| {
            let pair: String = pair.iter().collect();
            u8::from_str_radix(&pair, 16).map_err(|_| Error::BadHex)
        })
        .collect()
}

pub(crate) fn out_of_range(start: usize, len: usize, total: usize) -> RuntimeError {
    RuntimeError::new(format!(
        "{len} byte(s) at offset {start} are out of range for {total} byte(s)"
    ))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
