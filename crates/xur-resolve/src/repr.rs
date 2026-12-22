//! The integer values of `#[repr(inttype)]` enum variants.
//!
//! This is the one place that reads a `#[repr(..)]` attribute and evaluates
//! `Variant = value`; everything else looks the result up in
//! [`Resolutions::repr_values`](crate::Resolutions::repr_values).

use std::collections::HashMap;

use xur_ast::{
    Attribute, BinOpKind, Expr, ExprKind, LitKind, MetaItemInner, MetaItemKind, UnOp, Variant,
};
use xur_errors::Diag;
use xur_span::Span;

/// The integer type an enum is declared to be represented as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ReprInt {
    name: &'static str,
    min: i128,
    max: i128,
}

/// The integer types `#[repr(..)]` accepts. A variant's value is kept as an
/// `i64`, so a `u64` enum holds values up to `i64::MAX`.
const REPR_INTS: [ReprInt; 8] = [
    repr_int("u8", u8::MIN as i128, u8::MAX as i128),
    repr_int("u16", u16::MIN as i128, u16::MAX as i128),
    repr_int("u32", u32::MIN as i128, u32::MAX as i128),
    repr_int("u64", u64::MIN as i128, i64::MAX as i128),
    repr_int("i8", i8::MIN as i128, i8::MAX as i128),
    repr_int("i16", i16::MIN as i128, i16::MAX as i128),
    repr_int("i32", i32::MIN as i128, i32::MAX as i128),
    repr_int("i64", i64::MIN as i128, i64::MAX as i128),
];

const fn repr_int(name: &'static str, min: i128, max: i128) -> ReprInt {
    ReprInt { name, min, max }
}

/// The integer type named by a `#[repr(inttype)]` among `attrs`, if any.
pub(crate) fn repr_of(attrs: &[Attribute]) -> Option<ReprInt> {
    attrs
        .iter()
        .filter(|attr| {
            attr.meta
                .path
                .as_ident()
                .is_some_and(|ident| ident.name.as_str() == "repr")
        })
        .find_map(|attr| {
            let MetaItemKind::List(items) = &attr.meta.kind else {
                return None;
            };
            items.iter().find_map(|item| {
                let MetaItemInner::MetaItem(meta) = item else {
                    return None;
                };
                let name = meta.path.segments.last()?.ident.name;
                REPR_INTS.into_iter().find(|int| int.name == name.as_str())
            })
        })
}

/// The value of each of `variants`, in order, for an enum represented as
/// `repr`: the one written after `=`, or one more than the variant before
/// (zero for the first). A variant whose value is wrong has `None` and an
/// error in `diags`, as do the variants counting on from it.
pub(crate) fn variant_values(
    repr: ReprInt,
    variants: &[Variant],
    diags: &mut Vec<Diag>,
) -> Vec<Option<i64>> {
    let mut next = Some(0i128);
    let mut used: HashMap<i128, Span> = HashMap::new();
    let mut values = Vec::with_capacity(variants.len());
    for variant in variants {
        let (value, span) = match &variant.discriminant {
            Some(expr) => match eval_discriminant(expr) {
                Ok(value) => (Some(value), expr.span),
                Err(diag) => {
                    diags.push(diag);
                    (None, expr.span)
                }
            },
            None => (next, variant.ident.span),
        };
        let value = value.filter(|&value| {
            let fits = (repr.min..=repr.max).contains(&value);
            if !fits {
                let ReprInt { name, min, max } = repr;
                diags.push(
                    Diag::error(
                        format!("the value `{value}` does not fit this `{name}` enum"),
                        span,
                    )
                    .with_label(span, format!("its values are {min} to {max}")),
                );
            }
            fits
        });
        let value = value.filter(|&value| match used.get(&value) {
            Some(&previous) => {
                diags.push(
                    Diag::error(
                        format!("the value `{value}` is given to two variants"),
                        span,
                    )
                    .with_label(span, format!("`{}` is `{value}`", variant.ident.name))
                    .with_label(previous, "and so is this variant"),
                );
                false
            }
            None => {
                used.insert(value, span);
                true
            }
        });
        next = value.map(|value| value + 1);
        values.push(value.map(|value| value as i64));
    }
    values
}

/// Evaluates the value written for a variant: integer literals combined
/// with arithmetic and bit operators.
fn eval_discriminant(expr: &Expr) -> Result<i128, Diag> {
    let overflow = || Diag::error("this value is too large to compute", expr.span);
    match &expr.kind {
        ExprKind::Lit(lit) => match lit.kind {
            LitKind::Int(value) => Ok(value),
            LitKind::Str(_)
            | LitKind::ByteStr(_)
            | LitKind::Bool(_)
            | LitKind::Float(_)
            | LitKind::Err => Err(not_an_integer(expr)),
        },
        ExprKind::Paren(inner) => eval_discriminant(inner),
        ExprKind::Unary(UnOp::Neg, inner) => {
            eval_discriminant(inner)?.checked_neg().ok_or_else(overflow)
        }
        ExprKind::Binary(op, lhs, rhs) => {
            let (lhs, rhs) = (eval_discriminant(lhs)?, eval_discriminant(rhs)?);
            let shift = u32::try_from(rhs).ok();
            let value = match op.kind {
                BinOpKind::Add => lhs.checked_add(rhs),
                BinOpKind::Sub => lhs.checked_sub(rhs),
                BinOpKind::Mul => lhs.checked_mul(rhs),
                BinOpKind::Div | BinOpKind::Rem if rhs == 0 => {
                    return Err(Diag::error("this value divides by zero", expr.span));
                }
                BinOpKind::Div => lhs.checked_div(rhs),
                BinOpKind::Rem => lhs.checked_rem(rhs),
                BinOpKind::BitAnd => Some(lhs & rhs),
                BinOpKind::BitOr => Some(lhs | rhs),
                BinOpKind::BitXor => Some(lhs ^ rhs),
                // A shift that would drop set bits is an overflow too.
                BinOpKind::Shl => shift
                    .and_then(|shift| lhs.checked_shl(shift))
                    .filter(|shifted| shift.is_some_and(|shift| shifted >> shift == lhs)),
                BinOpKind::Shr => shift.and_then(|shift| lhs.checked_shr(shift)),
                BinOpKind::And
                | BinOpKind::Or
                | BinOpKind::Eq
                | BinOpKind::Ne
                | BinOpKind::Lt
                | BinOpKind::Le
                | BinOpKind::Gt
                | BinOpKind::Ge => return Err(not_an_integer(expr)),
            };
            value.ok_or_else(overflow)
        }
        // Names of constants and other variants are not evaluated here:
        // values are needed before names are resolved.
        _ => Err(not_an_integer(expr)),
    }
}

fn not_an_integer(expr: &Expr) -> Diag {
    Diag::error("a variant's value must be an integer", expr.span).with_label(
        expr.span,
        "only integer literals and arithmetic on them can be used here",
    )
}
