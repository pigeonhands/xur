//! Why the JIT left a function to the interpreter.
//!
//! [`analyze`](crate::analysis::analyze) returns one of these for the first
//! thing it finds outside the compiled kernel, so a fallback can say what to
//! change (or what the JIT still needs to learn) instead of only naming the
//! function.

use std::fmt;

/// The reason a function isn't compiled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reject {
    /// A closure body (it reads captured values).
    Closure,
    /// The parameter count and the declared parameter types disagree.
    ParamCount,
    /// Parameter `index` has no type the JIT can hold.
    UntypedParam { index: usize },
    /// The function has no body.
    NoBody,
    /// A block ends in a terminator the JIT doesn't lower.
    Terminator(String),
    /// An instruction the JIT doesn't lower.
    Instruction(String),
    /// A register needs two different native types.
    TypeConflict {
        register: u32,
        first: &'static str,
        second: &'static str,
    },
    /// A call's callee has no declared return type the JIT can hold.
    UntypedCallResult { callee: String },
    /// A binary operator's operands have different native types.
    MixedOperands {
        lhs: &'static str,
        rhs: &'static str,
    },
    /// A float operation the JIT doesn't lower (e.g. a bitwise op on floats).
    FloatOp(String),
    /// An integer literal outside the range of the type it's inferred as.
    LiteralOutOfRange { value: i64, ty: &'static str },
    /// An operator other than `==`/`!=` on `()`.
    UnitOp(String),
    /// An operator a bool does not have (`-a`, `a < b`, `a + b`).
    BoolOp(String),
    /// `-x` with `x` of an unsigned integer type, which raises.
    UnsignedNeg(&'static str),
    /// A field, index or pattern read on a native scalar, which has no fields.
    ScalarBase(&'static str),
    /// An `as` that builds a new heap value (e.g. `xs as [u8]`).
    HeapCoercion,
    /// A type check or coercion the JIT doesn't model.
    Coercion,
    /// A non-loop range bound that isn't a native integer.
    RangeBound,
    /// A `for` loop over a range whose bounds or item aren't `i64`.
    RangeLoopType,
    /// More heap values than one compiled function holds (256).
    TooManyHeapValues,
    /// A heap value produced by an instruction the JIT doesn't own.
    UnownedHeapValue { register: u32 },
    /// A conversion from a value of another sort: an integer type from a
    /// float or bool, a float type from an integer or bool.
    CastSource(&'static str),
    /// An input holding an untyped integer is assigned one of another type,
    /// or used as a value of any type.
    UntypedIntInput { register: u32, ty: &'static str },
    /// A result narrower than `i64` is computed from integers that may all
    /// still be untyped, which would compute as `i64`.
    MaybeUntyped { ty: &'static str },
    /// A function without `-> T` returns an untyped integer on some paths and
    /// a typed one on others.
    MixedIntReturn,
    /// A call's result is held as a native type that `callee`, compiled in
    /// the same group, doesn't return.
    CallResultMismatch { callee: String },
    /// A generic function builds a closure, which keeps the type arguments
    /// of the call that built it.
    GenericClosure,
}

impl fmt::Display for Reject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reject::Closure => f.write_str("it is a closure body"),
            Reject::ParamCount => f.write_str("its parameter types don't match its parameters"),
            Reject::UntypedParam { index } => {
                write!(f, "parameter {index} has no type the JIT can hold")
            }
            Reject::NoBody => f.write_str("it has no body"),
            Reject::Terminator(name) => write!(f, "`{name}` control flow isn't supported"),
            Reject::Instruction(name) => write!(f, "the `{name}` instruction isn't supported"),
            Reject::TypeConflict {
                register,
                first,
                second,
            } => write!(
                f,
                "register r{register} is used as both {first} and {second}"
            ),
            Reject::UntypedCallResult { callee } => {
                write!(f, "the result of `{callee}` has no type the JIT can hold")
            }
            Reject::MixedOperands { lhs, rhs } => {
                write!(f, "an operator mixes {lhs} and {rhs} operands")
            }
            Reject::FloatOp(op) => write!(f, "`{op}` on floats isn't supported"),
            Reject::UntypedIntInput { register, ty } => {
                write!(f, "input r{register} holds an untyped integer used as {ty}")
            }
            Reject::MaybeUntyped { ty } => {
                write!(
                    f,
                    "a {ty} is computed from integers that may still be untyped"
                )
            }
            Reject::MixedIntReturn => {
                f.write_str("it returns an untyped integer on some paths only")
            }
            Reject::LiteralOutOfRange { value, ty } => {
                write!(f, "the literal {value} doesn't fit its type `{ty}`")
            }
            Reject::UnitOp(op) => write!(f, "`{op}` on `()` isn't supported"),
            Reject::BoolOp(op) => write!(f, "`{op}` on bools isn't supported"),
            Reject::UnsignedNeg(ty) => write!(f, "it negates a {ty}, which has no negative values"),
            Reject::ScalarBase(what) => write!(f, "{what} on a native scalar"),
            Reject::HeapCoercion => f.write_str("an `as` that builds a new heap value"),
            Reject::Coercion => f.write_str("a type conversion the JIT doesn't model"),
            Reject::RangeBound => f.write_str("a range bound that isn't a native integer"),
            Reject::RangeLoopType => f.write_str("a range loop over non-i64 values"),
            Reject::TooManyHeapValues => f.write_str("more than 256 heap values"),
            Reject::UnownedHeapValue { register } => {
                write!(
                    f,
                    "register r{register} holds a heap value the JIT can't own"
                )
            }
            Reject::CastSource(ty) => write!(f, "an `as` cast from {ty}"),
            Reject::CallResultMismatch { callee } => {
                write!(
                    f,
                    "it holds the result of `{callee}` as another type than that returns"
                )
            }
            Reject::GenericClosure => f.write_str("it is generic and builds a closure"),
        }
    }
}

/// The variant name of an instruction or terminator, from its `Debug` form
/// (`MethodCall { .. }` → `MethodCall`), for [`Reject`] messages.
pub(crate) fn variant_name(value: &impl fmt::Debug) -> String {
    let debug = format!("{value:?}");
    debug
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .next()
        .unwrap_or_default()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How many reasons there are; [`position`] numbers them.
    const REASONS: usize = 27;

    /// A number for each reason, so that a new one cannot be added without
    /// this test learning of it.
    fn position(reason: &Reject) -> usize {
        match reason {
            Reject::Closure => 0,
            Reject::ParamCount => 1,
            Reject::UntypedParam { .. } => 2,
            Reject::NoBody => 3,
            Reject::Terminator(..) => 4,
            Reject::Instruction(..) => 5,
            Reject::TypeConflict { .. } => 6,
            Reject::UntypedCallResult { .. } => 7,
            Reject::MixedOperands { .. } => 8,
            Reject::FloatOp(..) => 9,
            Reject::LiteralOutOfRange { .. } => 10,
            Reject::UnitOp(..) => 11,
            Reject::BoolOp(..) => 12,
            Reject::ScalarBase(..) => 13,
            Reject::HeapCoercion => 14,
            Reject::Coercion => 15,
            Reject::RangeBound => 16,
            Reject::RangeLoopType => 17,
            Reject::TooManyHeapValues => 18,
            Reject::UnownedHeapValue { .. } => 19,
            Reject::CastSource(..) => 20,
            Reject::UntypedIntInput { .. } => 21,
            Reject::MixedIntReturn => 22,
            Reject::CallResultMismatch { .. } => 23,
            Reject::GenericClosure => 24,
            Reject::UnsignedNeg(..) => 25,
            Reject::MaybeUntyped { .. } => 26,
        }
    }

    /// One of each reason, with example names where a reason carries one.
    fn one_of_each() -> Vec<Reject> {
        vec![
            Reject::Closure,
            Reject::ParamCount,
            Reject::UntypedParam { index: 0 },
            Reject::NoBody,
            Reject::Terminator("Next".to_owned()),
            Reject::Instruction("Deref".to_owned()),
            Reject::TypeConflict {
                register: 1,
                first: "i64",
                second: "f64",
            },
            Reject::UntypedCallResult {
                callee: "f".to_owned(),
            },
            Reject::MixedOperands {
                lhs: "i64",
                rhs: "f64",
            },
            Reject::FloatOp("BitAnd".to_owned()),
            Reject::LiteralOutOfRange {
                value: 300,
                ty: "u8",
            },
            Reject::UnitOp("Add".to_owned()),
            Reject::BoolOp("Lt".to_owned()),
            Reject::ScalarBase("a field read"),
            Reject::HeapCoercion,
            Reject::Coercion,
            Reject::RangeBound,
            Reject::RangeLoopType,
            Reject::TooManyHeapValues,
            Reject::UnownedHeapValue { register: 1 },
            Reject::CastSource("f64"),
            Reject::UntypedIntInput {
                register: 1,
                ty: "u8",
            },
            Reject::MaybeUntyped { ty: "u8" },
            Reject::MixedIntReturn,
            Reject::CallResultMismatch {
                callee: "f".to_owned(),
            },
            Reject::GenericClosure,
            Reject::UnsignedNeg("u8"),
        ]
    }

    /// The README lists every reason a function stays interpreted, worded as
    /// the JIT reports it.
    #[test]
    fn the_readme_lists_every_reason() {
        let readme = include_str!("../../../README.md");
        let reasons = one_of_each();
        let mut listed = [false; REASONS];
        for reason in &reasons {
            listed[position(reason)] = true;
            let line = format!("- {reason}");
            assert!(
                readme
                    .lines()
                    .any(|readme_line| readme_line.starts_with(&line)),
                "the README's list of what stays interpreted lacks:\n{line}"
            );
        }
        assert!(
            listed.iter().all(|listed| *listed),
            "a reason has no example"
        );
    }
}
