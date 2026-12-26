//! Operators on values, checked at runtime.
//!
//! Integers and floats don't mix. Integer arithmetic WRAPS to the result's
//! width on overflow (like Rust's release mode); division by zero is still an
//! error. An integer literal is untyped until it meets a typed integer: then
//! it takes that type (`x * 2` with a u8 `x` is u8 arithmetic, and a literal
//! that doesn't fit raises), and two untyped integers compute as i64 and stay
//! untyped. Otherwise a binary op's result type is the wider of the two
//! operands and signed if either is; a shift keeps the left operand's type
//! and masks the count to its width; floats keep their width (f32 ⊕ f32 stays
//! f32). Strings, lists and bytes can be concatenated with `+`, and indexed
//! with a range to slice them.

use std::cmp::Ordering;

use xur_ast::{BinOpKind, UnOp};
use xur_runtime::{
    FloatValue, IntValue, MapKey, Range, RunResult, RuntimeError, RuntimeErrorKind, Value, lock,
};

use crate::interp::Interp;

/// An error for operands of the wrong type.
fn type_error(message: String) -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::Type, message)
}

/// An error for an index or key that isn't there.
fn index_error(message: String) -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::Index, message)
}

/// The error for `/` or `%` by zero.
pub(crate) fn division_by_zero() -> RuntimeError {
    RuntimeError::of_kind(RuntimeErrorKind::Arithmetic, "attempt to divide by zero")
}

/// The operators that are not `+ - * / %`, as a pattern: an arithmetic
/// function names them, so that a new operator has to be placed.
macro_rules! not_arithmetic_kinds {
    () => {
        BinOpKind::BitAnd
            | BinOpKind::BitOr
            | BinOpKind::BitXor
            | BinOpKind::Shl
            | BinOpKind::Shr
            | BinOpKind::And
            | BinOpKind::Or
            | BinOpKind::Eq
            | BinOpKind::Ne
            | BinOpKind::Lt
            | BinOpKind::Le
            | BinOpKind::Gt
            | BinOpKind::Ge
    };
}

/// The error for an arithmetic function handed an operator that isn't one.
#[cold]
fn not_arithmetic(op: BinOpKind) -> RuntimeError {
    type_error(format!("`{op}` is not an arithmetic operator"))
}

pub(crate) fn unary(op: UnOp, value: &Value) -> RunResult<Value> {
    match (op, value) {
        (UnOp::Neg, Value::Int(i)) => i.negated().map(Value::Int).ok_or_else(|| {
            RuntimeError::of_kind(
                RuntimeErrorKind::Arithmetic,
                format!("cannot negate a `{}`", i.kind().name()),
            )
        }),
        (UnOp::Neg, Value::Float(f)) => Ok(Value::Float(f.negate())),
        (UnOp::Not, Value::Bool(b)) => Ok(Value::Bool(!b)),
        (UnOp::BitNot, Value::Int(i)) => Ok(Value::Int(i.bit_not())),
        _ => Err(type_error(format!(
            "cannot apply `{}` to {}",
            op.as_str(),
            value.kind()
        ))),
    }
}

impl Interp<'_> {
    pub(crate) fn coerce_repr(&self, value: &Value) -> Option<Value> {
        if let Value::Adt(adt) = value
            && adt.fields.is_empty()
        {
            let program = self.shared.program();
            return program
                .resolutions()
                .repr_value_of(adt.ctor)
                .map(Value::int);
        }
        None
    }

    #[inline]
    pub(crate) fn binary(&self, op: BinOpKind, lhs: &Value, rhs: &Value) -> RunResult<Value> {
        use BinOpKind::*;
        // Fast path: both operands are plain ints (the common case in
        // arithmetic-heavy code). Only `Adt`s ever coerce, so this skips both
        // `coerce_repr` calls and the general tuple match. `And`/`Or` aren't
        // valid on ints, so they fall through to the slow path's error.
        if let (Value::Int(a), Value::Int(b)) = (lhs, rhs) {
            match op {
                Add | Sub | Mul | Div | Rem => return int_arith(op, *a, *b),
                BitAnd => return int_bitwise(*a, *b, |x, y| x & y),
                BitOr => return int_bitwise(*a, *b, |x, y| x | y),
                BitXor => return int_bitwise(*a, *b, |x, y| x ^ y),
                Shl => return shift_left(*a, *b),
                Shr => return shift_right(*a, *b),
                Eq => return Ok(Value::Bool(a == b)),
                Ne => return Ok(Value::Bool(a != b)),
                Lt => return Ok(Value::Bool(a.cmp(b).is_lt())),
                Le => return Ok(Value::Bool(a.cmp(b).is_le())),
                Gt => return Ok(Value::Bool(a.cmp(b).is_gt())),
                Ge => return Ok(Value::Bool(a.cmp(b).is_ge())),
                And | Or => {}
            }
        }
        // Arithmetic on two `f64`s, which needs no coercion either. The other
        // operators have rules of their own there (comparing a NaN raises).
        if let (Value::Float(FloatValue::F64(a)), Value::Float(FloatValue::F64(b))) = (lhs, rhs) {
            // Each returns at once: this is inlined into the dispatch loop.
            let float = |result| Ok(Value::Float(FloatValue::F64(result)));
            match op {
                Add => return float(a + b),
                Sub => return float(a - b),
                Mul => return float(a * b),
                Div => return float(a / b),
                Rem | BitAnd | BitOr | BitXor | Shl | Shr | Eq | Ne | Lt | Le | Gt | Ge | And
                | Or => {}
            }
        }
        self.binary_slow(op, lhs, rhs)
    }

    /// The uncommon binary cases: equality, repr-coercion, float remainders,
    /// comparisons and `f32`s, strings, lists, bytes, pointers, bools, and the
    /// type-mismatch error. Kept out of the hot `binary` path (and marked
    /// `#[cold]`) so the integer and `f64` fast paths stay small enough to
    /// inline into the dispatch loop.
    #[cold]
    fn binary_slow(&self, op: BinOpKind, lhs: &Value, rhs: &Value) -> RunResult<Value> {
        use BinOpKind::*;
        if op == Eq {
            return Ok(Value::Bool(self.values_eq(lhs, rhs)));
        }
        if op == Ne {
            return Ok(Value::Bool(!self.values_eq(lhs, rhs)));
        }
        let lhs_c = self.coerce_repr(lhs);
        let lhs = lhs_c.as_ref().unwrap_or(lhs);
        let rhs_c = self.coerce_repr(rhs);
        let rhs = rhs_c.as_ref().unwrap_or(rhs);
        let result = match (op, lhs, rhs) {
            (Add | Sub | Mul | Div | Rem, Value::Int(a), Value::Int(b)) => {
                Some(int_arith(op, *a, *b)?)
            }
            (BitAnd, Value::Int(a), Value::Int(b)) => Some(int_bitwise(*a, *b, |x, y| x & y)?),
            (BitOr, Value::Int(a), Value::Int(b)) => Some(int_bitwise(*a, *b, |x, y| x | y)?),
            (BitXor, Value::Int(a), Value::Int(b)) => Some(int_bitwise(*a, *b, |x, y| x ^ y)?),
            (Shl, Value::Int(a), Value::Int(b)) => Some(shift_left(*a, *b)?),
            (Shr, Value::Int(a), Value::Int(b)) => Some(shift_right(*a, *b)?),
            (Add | Sub | Mul | Div | Rem, Value::Float(a), Value::Float(b)) => {
                Some(Value::Float(float_arith(op, *a, *b)?))
            }
            (Add, Value::Str(a), Value::Str(b)) => Some(Value::str_shared(concat(a, b))),
            (Add, Value::List(a), Value::List(b)) => Some(Value::list(
                [lock(a).items.clone(), lock(b).items.clone()].concat(),
            )),
            (Add, Value::Bytes(a), Value::Bytes(b)) => {
                Some(Value::bytes([lock(a).clone(), lock(b).clone()].concat()))
            }
            (
                Add | Sub | BitAnd | BitOr,
                Value::Ptr(_) | Value::ForeignPtr(_),
                Value::Int(_) | Value::Ptr(_) | Value::ForeignPtr(_),
            ) => pointer_binary(op, lhs, rhs),
            (Lt, _, _) => compare(lhs, rhs).map(|ordering| Value::Bool(ordering.is_lt())),
            (Le, _, _) => compare(lhs, rhs).map(|ordering| Value::Bool(ordering.is_le())),
            (Gt, _, _) => compare(lhs, rhs).map(|ordering| Value::Bool(ordering.is_gt())),
            (Ge, _, _) => compare(lhs, rhs).map(|ordering| Value::Bool(ordering.is_ge())),
            (And, Value::Bool(a), Value::Bool(b)) => Some(Value::Bool(*a && *b)),
            (Or, Value::Bool(a), Value::Bool(b)) => Some(Value::Bool(*a || *b)),
            _ => None,
        };
        result.ok_or_else(|| {
            type_error(format!(
                "cannot apply `{op}` to {} and {}",
                lhs.kind(),
                rhs.kind()
            ))
        })
    }

    /// `==`: structural, with native objects compared by their Rust
    /// `PartialEq`.
    pub(crate) fn values_eq(&self, lhs: &Value, rhs: &Value) -> bool {
        match (lhs, rhs) {
            (Value::Native(a), Value::Native(b)) => self.shared.registry.native_eq(a, b),
            _ => {
                let lhs_c = self.coerce_repr(lhs);
                let rhs_c = self.coerce_repr(rhs);
                match (&lhs_c, &rhs_c) {
                    // Two repr enums compare structurally (same variant) — they
                    // must NOT match just because they share a discriminant.
                    (Some(_), Some(_)) => lhs == rhs,
                    // A repr enum vs a plain int coerces the enum to its value.
                    (Some(l), None) => l == rhs,
                    (None, Some(r)) => lhs == r,
                    (None, None) => lhs == rhs,
                }
            }
        }
    }
}

/// The two operands of an integer op with any untyped literal settled: one
/// beside a typed integer takes its type (raising, as a type check does, if
/// it doesn't fit), and two untyped ones are computed as i64. `untyped` says
/// the result should be untyped again.
struct Settled {
    a: IntValue,
    b: IntValue,
    untyped: bool,
}

fn settle(a: IntValue, b: IntValue) -> RunResult<Settled> {
    let adopt = |literal: IntValue, typed: IntValue| {
        literal.adopt(typed.kind()).ok_or_else(|| {
            type_error(format!(
                "expected `{}`, found {literal}",
                typed.kind().name()
            ))
        })
    };
    Ok(match (a, b) {
        (IntValue::Untyped(x), IntValue::Untyped(y)) => Settled {
            a: IntValue::I64(x),
            b: IntValue::I64(y),
            untyped: true,
        },
        (IntValue::Untyped(_), typed) => Settled {
            a: adopt(a, typed)?,
            b,
            untyped: false,
        },
        (typed, IntValue::Untyped(_)) => Settled {
            a,
            b: adopt(b, typed)?,
            untyped: false,
        },
        _ => Settled {
            a,
            b,
            untyped: false,
        },
    })
}

/// `value`, an i64 computed from two untyped integers, as untyped again.
fn untyped_again(value: Value) -> Value {
    match value {
        Value::Int(IntValue::I64(v)) => Value::untyped_int(v),
        other => other,
    }
}

fn int_arith(op: BinOpKind, a: IntValue, b: IntValue) -> RunResult<Value> {
    // Fast path for the common i64-wide cases: two untyped literals stay
    // untyped; an untyped literal beside an i64 is one (any literal fits).
    use IntValue::{I64, Untyped};
    match (a, b) {
        (Untyped(x), Untyped(y)) => return Ok(Value::Int(Untyped(i64_arith(op, x, y)?))),
        (I64(x) | Untyped(x), I64(y)) | (I64(x), Untyped(y)) => {
            return Ok(Value::Int(I64(i64_arith(op, x, y)?)));
        }
        _ => {}
    }
    let Settled { a, b, untyped } = settle(a, b)?;
    let value = typed_int_arith(op, a, b)?;
    Ok(if untyped { untyped_again(value) } else { value })
}

/// `x op y` on i64s, wrapping; a division by zero raises.
fn i64_arith(op: BinOpKind, x: i64, y: i64) -> RunResult<i64> {
    Ok(match op {
        BinOpKind::Div | BinOpKind::Rem if y == 0 => {
            return Err(division_by_zero());
        }
        BinOpKind::Add => x.wrapping_add(y),
        BinOpKind::Sub => x.wrapping_sub(y),
        BinOpKind::Mul => x.wrapping_mul(y),
        BinOpKind::Div => x.wrapping_div(y),
        BinOpKind::Rem => x.wrapping_rem(y),
        not_arithmetic_kinds!() => return Err(not_arithmetic(op)),
    })
}

fn typed_int_arith(op: BinOpKind, a: IntValue, b: IntValue) -> RunResult<Value> {
    use IntValue::*;
    // Fast path: same-width operands do native wrapping arithmetic on the
    // concrete Rust type, skipping the i128 widen -> promote_type -> wrap
    // round-trip. For equal widths this is bit-for-bit identical to the slow
    // path (which widens to i128, wraps, then narrows back to that same width).
    macro_rules! native {
        ($x:expr, $y:expr, $ctor:path) => {{
            let r = match op {
                BinOpKind::Div | BinOpKind::Rem if $y == 0 => {
                    return Err(division_by_zero());
                }
                BinOpKind::Add => $x.wrapping_add($y),
                BinOpKind::Sub => $x.wrapping_sub($y),
                BinOpKind::Mul => $x.wrapping_mul($y),
                BinOpKind::Div => $x.wrapping_div($y),
                BinOpKind::Rem => $x.wrapping_rem($y),
                not_arithmetic_kinds!() => return Err(not_arithmetic(op)),
            };
            return Ok(Value::Int($ctor(r)));
        }};
    }
    match (a, b) {
        (I8(x), I8(y)) => native!(x, y, I8),
        (I16(x), I16(y)) => native!(x, y, I16),
        (I32(x), I32(y)) => native!(x, y, I32),
        (I64(x), I64(y)) => native!(x, y, I64),
        (U8(x), U8(y)) => native!(x, y, U8),
        (U16(x), U16(y)) => native!(x, y, U16),
        (U32(x), U32(y)) => native!(x, y, U32),
        (U64(x), U64(y)) => native!(x, y, U64),
        _ => {}
    }
    let (ai, bi) = (a.to_i128(), b.to_i128());
    // Division/remainder by zero is an error; everything else wraps to the
    // result width. i128 is wide enough that wrapping only kicks in at the final
    // narrow for operands up to 64 bits, matching Rust's `wrapping_*`.
    let result = match op {
        BinOpKind::Div | BinOpKind::Rem if bi == 0 => {
            return Err(division_by_zero());
        }
        BinOpKind::Add => ai.wrapping_add(bi),
        BinOpKind::Sub => ai.wrapping_sub(bi),
        BinOpKind::Mul => ai.wrapping_mul(bi),
        BinOpKind::Div => ai.wrapping_div(bi),
        BinOpKind::Rem => ai.wrapping_rem(bi),
        not_arithmetic_kinds!() => return Err(not_arithmetic(op)),
    };
    let (signed, width) = IntValue::promote_type(a, b);
    Ok(Value::Int(IntValue::wrap(result, signed, width)))
}

fn int_bitwise(a: IntValue, b: IntValue, op: impl FnOnce(i128, i128) -> i128) -> RunResult<Value> {
    let Settled { a, b, untyped } = settle(a, b)?;
    let result = op(a.to_i128(), b.to_i128());
    let (signed, width) = IntValue::promote_type(a, b);
    let value = Value::Int(IntValue::wrap(result, signed, width));
    Ok(if untyped { untyped_again(value) } else { value })
}

fn float_arith(op: BinOpKind, a: FloatValue, b: FloatValue) -> RunResult<FloatValue> {
    use BinOpKind::*;
    macro_rules! compute {
        ($x:expr, $y:expr) => {
            match op {
                Add => $x + $y,
                Sub => $x - $y,
                Mul => $x * $y,
                Div => $x / $y,
                Rem => $x % $y,
                not_arithmetic_kinds!() => return Err(not_arithmetic(op)),
            }
        };
    }
    // Preserve width: f32 ⊕ f32 stays f32 (computed in f32); otherwise f64.
    Ok(match (a, b) {
        (FloatValue::F32(x), FloatValue::F32(y)) => FloatValue::F32(compute!(x, y)),
        (FloatValue::F32(_) | FloatValue::F64(_), FloatValue::F32(_) | FloatValue::F64(_)) => {
            FloatValue::F64(compute!(a.as_f64(), b.as_f64()))
        }
    })
}

/// The error for a shift by `count`, which is negative or too large.
pub(crate) fn invalid_shift_amount(count: IntValue) -> RuntimeError {
    RuntimeError::of_kind(
        RuntimeErrorKind::Arithmetic,
        format!("invalid shift amount: {count}"),
    )
}

fn shift_amount(a: IntValue, b: IntValue) -> RunResult<u32> {
    let count = b.to_u32().ok_or_else(|| invalid_shift_amount(b))?;
    // Mask the count to the left operand's bit width, as Rust's wrapping shifts do.
    Ok(count % (a.width() as u32 * 8))
}

fn shift_left(a: IntValue, b: IntValue) -> RunResult<Value> {
    let shift = shift_amount(a, b)?;
    // Result keeps the LEFT operand's type; the count never influences it.
    let result = a.to_i128().wrapping_shl(shift);
    Ok(shifted(a, result))
}

fn shift_right(a: IntValue, b: IntValue) -> RunResult<Value> {
    let shift = shift_amount(a, b)?;
    // to_i128 sign/zero-extends per the left type, so `>>` is arithmetic for a
    // signed operand and logical for an unsigned one; wrap back to the left type.
    let result = a.to_i128() >> shift;
    Ok(shifted(a, result))
}

/// A shift's `result` in the left operand `a`'s type: an untyped left
/// operand gives an untyped result.
fn shifted(a: IntValue, result: i128) -> Value {
    let value = Value::Int(IntValue::wrap(result, a.is_signed(), a.width()));
    if a.is_untyped() {
        untyped_again(value)
    } else {
        value
    }
}

/// `pointer op rhs`: the pointer moved or masked, in its own memory, or the
/// distance between two pointers into one memory.
fn pointer_binary(op: BinOpKind, lhs: &Value, rhs: &Value) -> Option<Value> {
    let pointer = lhs.as_pointer()?;
    let from = pointer.address;
    let address = match (op, rhs) {
        (BinOpKind::Add, Value::Int(n)) => from.wrapping_add(n.to_i128() as u64),
        (BinOpKind::Sub, Value::Int(n)) => from.wrapping_sub(n.to_i128() as u64),
        (BinOpKind::BitAnd, Value::Int(mask)) => from & mask.to_i128() as u64,
        (BinOpKind::BitOr, Value::Int(mask)) => from | mask.to_i128() as u64,
        (BinOpKind::Sub, other) => {
            // Which also says whether they are into one memory.
            compare(lhs, rhs)?;
            let to = other.as_pointer()?.address;
            return Some(Value::int((from as i64).wrapping_sub(to as i64)));
        }
        _ => return None,
    };
    Some(lhs.with_pointer(pointer.at(address)))
}

fn compare(lhs: &Value, rhs: &Value) -> Option<Ordering> {
    match (lhs, rhs) {
        (Value::Int(a), Value::Int(b)) => Some(a.cmp(b)),
        (Value::Float(a), Value::Float(b)) => a.as_f64().partial_cmp(&b.as_f64()),
        (Value::Str(a), Value::Str(b)) => Some(a.cmp(b)),
        (Value::Ptr(a), Value::Ptr(b)) => Some(a.cmp(b)),
        (Value::ForeignPtr(a), Value::ForeignPtr(b)) if a.is_in(b.memory()) => {
            Some(a.pointer.cmp(&b.pointer))
        }
        _ => None,
    }
}

/// `base[index]`: an element, or for a range a slice. Never inlined: its one
/// caller is the dispatch loop, which all these cases would crowd.
#[inline(never)]
pub(crate) fn index(base: &Value, index: &Value) -> RunResult<Value> {
    match (base, index) {
        (Value::List(items), Value::Int(i)) => {
            let items = lock(items);
            let idx = i.to_i64().ok_or_else(|| out_of_range(*i, items.len()))?;
            position(idx, items.len()).map(|i| items[i].clone())
        }
        (Value::Bytes(bytes), Value::Int(i)) => {
            let bytes = lock(bytes);
            let idx = i.to_i64().ok_or_else(|| out_of_range(*i, bytes.len()))?;
            position(idx, bytes.len()).map(|i| Value::Int(IntValue::U8(bytes[i])))
        }
        (Value::Tuple(items), Value::Int(i)) => {
            let idx = i.to_i64().ok_or_else(|| out_of_range(*i, items.len()))?;
            position(idx, items.len()).map(|i| items[i].clone())
        }
        (Value::List(items), Value::Range(range)) => {
            let items = lock(items);
            Ok(Value::list(items[slice(range, items.len())?].to_vec()))
        }
        (Value::Bytes(bytes), Value::Range(range)) => {
            let bytes = lock(bytes);
            Ok(Value::bytes(bytes[slice(range, bytes.len())?].to_vec()))
        }
        (Value::Tuple(items), Value::Range(range)) => {
            Ok(Value::tuple(items[slice(range, items.len())?].to_vec()))
        }
        (Value::Str(s), Value::Range(range)) => {
            let chars: Vec<char> = s.chars().collect();
            let text: String = chars[slice(range, chars.len())?].iter().collect();
            Ok(Value::str(&text))
        }
        (Value::Map(map), key) => {
            let k = MapKey::new(key.clone())?;
            map.get(&k)
                .map(|v| v.value().clone())
                .ok_or_else(|| index_error(format!("key not found: {}", index.kind())))
        }
        _ => Err(type_error(format!(
            "cannot index {} with {}",
            base.kind(),
            index.kind()
        ))),
    }
}

pub(crate) fn set_index(
    interp: &crate::interp::Interp,
    base: &Value,
    index: &Value,
    value: Value,
) -> RunResult<()> {
    match (base, index) {
        (Value::List(list), Value::Int(i)) => {
            let mut items = lock(list);
            let value = match crate::types::admitted_number(&items.elem, &value) {
                Some(number) => number,
                // Checking anything else may look at the list, or at others.
                None => {
                    drop(items);
                    let value = interp.admit(list, value)?;
                    items = lock(list);
                    value
                }
            };
            let idx = i.to_i64().ok_or_else(|| out_of_range(*i, items.len()))?;
            let i = position(idx, items.len())?;
            items[i] = value;
            Ok(())
        }
        (Value::Bytes(bytes), Value::Int(i)) => {
            let byte = match value {
                Value::Int(n) => u8::try_from(n.to_i128())
                    .map_err(|_| type_error(format!("{n} is not a byte (0 to 255)")))?,
                other => {
                    return Err(type_error(format!(
                        "expected a byte, found {}",
                        other.kind()
                    )));
                }
            };
            let mut bytes = lock(bytes);
            let idx = i.to_i64().ok_or_else(|| out_of_range(*i, bytes.len()))?;
            let i = position(idx, bytes.len())?;
            bytes[i] = byte;
            Ok(())
        }
        (Value::Map(map), key) => {
            map.insert(MapKey::new(key.clone())?, value);
            Ok(())
        }
        _ => Err(type_error(format!(
            "cannot assign to an index of {}",
            base.kind()
        ))),
    }
}

/// The positions a range covers in a sequence of length `len`: a missing
/// start is 0 and a missing end is `len`.
fn slice(range: &Range, len: usize) -> RunResult<std::ops::Range<usize>> {
    let bound =
        |b: i64| usize::try_from(b).map_err(|_| index_error(format!("{b} is not a valid index")));
    let start = range.start.map_or(Ok(0), bound)?;
    let end = match range.end {
        Some(end) => bound(end)? + usize::from(range.inclusive),
        None => len,
    };
    if start > end || end > len {
        return Err(index_error(format!(
            "range {start}..{end} is out of range for length {len}"
        )));
    }
    Ok(start..end)
}

fn position(index: i64, len: usize) -> RunResult<usize> {
    usize::try_from(index)
        .ok()
        .filter(|&i| i < len)
        .ok_or_else(|| index_error(format!("index {index} is out of range for length {len}")))
}

fn out_of_range(index: IntValue, len: usize) -> RuntimeError {
    index_error(format!("index {index} is out of range for length {len}"))
}

/// `first` followed by `second`, built in the one allocation the result
/// lives in.
fn concat(first: &str, second: &str) -> std::sync::Arc<str> {
    // Both halves know their length, so collecting allocates once.
    let bytes: std::sync::Arc<[u8]> = first.bytes().chain(second.bytes()).collect();
    // SAFETY: the bytes are two valid UTF-8 strings end to end, which is
    // valid UTF-8, and `str` has the layout of `[u8]`, so the pointer is to
    // a valid `str` in an allocation `std::sync::Arc<str>` may own.
    unsafe { std::sync::Arc::from_raw(std::sync::Arc::into_raw(bytes) as *const str) }
}

#[cfg(test)]
mod tests {
    use xur_ast::BinOpKind::*;
    use xur_runtime::IntValue::{self, *};
    use xur_runtime::Value;

    use super::int_arith;

    /// Runs `int_arith` and unwraps the integer result.
    fn int(op: xur_ast::BinOpKind, a: IntValue, b: IntValue) -> IntValue {
        match int_arith(op, a, b).expect("arith ok") {
            Value::Int(i) => i,
            other => panic!("expected int, got {other:?}"),
        }
    }

    #[test]
    fn same_width_fast_path_wraps_like_native() {
        // i64 overflow wraps exactly as Rust's wrapping_* would.
        assert_eq!(int(Add, I64(i64::MAX), I64(1)), I64(i64::MIN));
        assert_eq!(int(Sub, I64(i64::MIN), I64(1)), I64(i64::MAX));
        assert_eq!(
            int(Mul, I64(i64::MAX), I64(2)),
            I64(i64::MAX.wrapping_mul(2))
        );
        // Signed div/rem overflow: MIN / -1 wraps to MIN, rem is 0.
        assert_eq!(int(Div, I64(i64::MIN), I64(-1)), I64(i64::MIN));
        assert_eq!(int(Rem, I64(i64::MIN), I64(-1)), I64(0));
        // Narrow widths wrap within their own width, signed and unsigned.
        assert_eq!(int(Add, I8(127), I8(1)), I8(-128));
        assert_eq!(int(Mul, I8(16), I8(16)), I8(0)); // 256 -> 0
        assert_eq!(int(Add, U8(255), U8(1)), U8(0));
        assert_eq!(int(Sub, U8(0), U8(1)), U8(255));
        assert_eq!(int(Rem, I32(17), I32(5)), I32(2));
    }

    #[test]
    fn mixed_width_falls_back_to_slow_path() {
        // Different widths skip the fast path and promote to the wider type.
        assert_eq!(int(Add, I8(1), I64(2)), I64(3));
        assert_eq!(int(Mul, I32(1000), I64(1000)), I64(1_000_000));
    }

    #[test]
    fn an_operator_that_is_not_arithmetic_is_refused() {
        // Not computed as a remainder.
        assert!(int_arith(Shl, I64(8), I64(3)).is_err()); // i64 fast path
        assert!(int_arith(BitAnd, I8(8), I8(3)).is_err()); // same width
        assert!(int_arith(Eq, I8(8), I64(3)).is_err()); // mixed widths
    }

    #[test]
    fn div_and_rem_by_zero_error() {
        assert!(int_arith(Div, I64(1), I64(0)).is_err()); // fast path
        assert!(int_arith(Rem, I64(1), I64(0)).is_err()); // fast path
        assert!(int_arith(Div, I8(1), I64(0)).is_err()); // slow path (mixed)
    }
}
