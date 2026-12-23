//! `std::decimal` — exact decimal numbers backed by `rust_decimal`: up to 28 or 29
//! significant digits (96 bits), at most 28 of them after the point.

use facet::Facet;
use rust_decimal::Decimal;
use xur_runtime::{Registry, XurStr};

/// Wrapper so we can derive Facet and register as a native type.
#[derive(Clone, Copy, Facet)]
#[facet(opaque)]
pub struct XurDecimal(pub Decimal);

/// A recoverable error from a `std::decimal` operation. Scripts can match the
/// variant, e.g. `Err(decimal::Error::Parse(msg))`.
#[derive(Clone, Copy, Facet)]
#[repr(C)]
pub enum Error {
    /// The value does not fit the requested numeric type, or a float cannot be
    /// represented as a decimal.
    OutOfRange,
    /// The string is not a valid decimal number.
    Parse,
    /// A division or remainder by zero.
    DivisionByZero,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::OutOfRange => "value out of range for the target type",
            Error::Parse => "invalid decimal string",
            Error::DivisionByZero => "division by zero",
        })
    }
}

impl std::fmt::Display for XurDecimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl XurDecimal {
    /// Pack into the .NET `System.Decimal` memory layout as two u64 register
    /// values (System V AMD64 ABI).
    ///
    /// .NET layout: `[flags:u32, hi:u32, lo:u32, mid:u32]`
    /// Register 1 (rdi/rsi): `flags | hi << 32`
    /// Register 2 (rsi/rdx): `lo | mid << 32`
    pub fn to_dotnet_regs(&self) -> [u64; 2] {
        let bytes = self.0.serialize();
        // serialize() = [flags(4), lo(4), mid(4), hi(4)]
        let flags = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let lo = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let mid = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let hi = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        // .NET memory order: [flags, hi, lo, mid]
        let reg0 = (flags as u64) | ((hi as u64) << 32);
        let reg1 = (lo as u64) | ((mid as u64) << 32);
        [reg0, reg1]
    }

    /// Unpack from two u64 register values in the .NET `System.Decimal` ABI layout.
    pub fn from_dotnet_regs(regs: [u64; 2]) -> Self {
        let flags = regs[0] as u32;
        let hi = (regs[0] >> 32) as u32;
        let lo = regs[1] as u32;
        let mid = (regs[1] >> 32) as u32;
        // serialize() format = [flags, lo, mid, hi]
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&flags.to_le_bytes());
        bytes[4..8].copy_from_slice(&lo.to_le_bytes());
        bytes[8..12].copy_from_slice(&mid.to_le_bytes());
        bytes[12..16].copy_from_slice(&hi.to_le_bytes());
        XurDecimal(Decimal::deserialize(bytes))
    }
}

/// The result of checked arithmetic, which is `None` when it does not fit.
fn in_range(result: Option<Decimal>) -> Result<XurDecimal, Error> {
    result.map(XurDecimal).ok_or(Error::OutOfRange)
}

pub(crate) fn register(registry: &Registry) {
    let mut m = registry.module("std::decimal");

    m.ty::<Error>();

    m.ty_named::<XurDecimal>("Decimal")
        .method("scale", |d: &XurDecimal| -> i64 { d.0.scale() as i64 })
        .method("is_sign_negative", |d: &XurDecimal| -> bool {
            d.0.is_sign_negative()
        })
        .method("is_sign_positive", |d: &XurDecimal| -> bool {
            d.0.is_sign_positive()
        })
        .method("abs", |d: &XurDecimal| -> XurDecimal {
            XurDecimal(d.0.abs())
        })
        .method("floor", |d: &XurDecimal| -> XurDecimal {
            XurDecimal(d.0.floor())
        })
        .method("ceil", |d: &XurDecimal| -> XurDecimal {
            XurDecimal(d.0.ceil())
        })
        .method("round", |d: &XurDecimal| -> XurDecimal {
            XurDecimal(d.0.round())
        })
        .named_method(
            "round_dp",
            &["dp"],
            |d: &XurDecimal, dp: u32| -> XurDecimal { XurDecimal(d.0.round_dp(dp)) },
        )
        .named_method(
            "add",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> Result<XurDecimal, Error> {
                in_range(d.0.checked_add(other.0))
            },
        )
        .named_method(
            "sub",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> Result<XurDecimal, Error> {
                in_range(d.0.checked_sub(other.0))
            },
        )
        .named_method(
            "mul",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> Result<XurDecimal, Error> {
                in_range(d.0.checked_mul(other.0))
            },
        )
        .named_method(
            "div",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> Result<XurDecimal, Error> {
                if other.0.is_zero() {
                    return Err(Error::DivisionByZero);
                }
                in_range(d.0.checked_div(other.0))
            },
        )
        .named_method(
            "rem",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> Result<XurDecimal, Error> {
                if other.0.is_zero() {
                    return Err(Error::DivisionByZero);
                }
                in_range(d.0.checked_rem(other.0))
            },
        )
        .method("neg", |d: &XurDecimal| -> XurDecimal { XurDecimal(-d.0) })
        .method("is_zero", |d: &XurDecimal| -> bool { d.0.is_zero() })
        // -1, 0 or 1 as this is less than, equal to or greater than `other`;
        // `3` and `3.00` are equal.
        .named_method(
            "cmp",
            &["other"],
            |d: &XurDecimal, other: XurDecimal| -> i64 {
                match d.0.cmp(&other.0) {
                    std::cmp::Ordering::Less => -1,
                    std::cmp::Ordering::Equal => 0,
                    std::cmp::Ordering::Greater => 1,
                }
            },
        )
        .method("to_int", |d: &XurDecimal| -> Result<i64, Error> {
            use rust_decimal::prelude::ToPrimitive;
            d.0.to_i64().ok_or(Error::OutOfRange)
        })
        .method("to_float", |d: &XurDecimal| -> Result<f64, Error> {
            use rust_decimal::prelude::ToPrimitive;
            d.0.to_f64().ok_or(Error::OutOfRange)
        });

    m.named_function("from_int", &["value"], |value: i64| -> XurDecimal {
        XurDecimal(Decimal::from(value))
    });
    m.named_function(
        "from_float",
        &["value"],
        |value: f64| -> Result<XurDecimal, Error> {
            Decimal::try_from(value)
                .map(XurDecimal)
                .map_err(|_| Error::OutOfRange)
        },
    );
    m.named_function(
        "from_str",
        &["value"],
        |value: XurStr| -> Result<XurDecimal, Error> {
            value
                .parse::<Decimal>()
                .map(XurDecimal)
                .map_err(|_| Error::Parse)
        },
    );
}
