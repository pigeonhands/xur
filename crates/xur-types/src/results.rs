//! What inference found, keyed by AST node.

use std::collections::HashMap;

use xur_ast::NodeId;
use xur_resolve::{DefId, NativeFnId};
use xur_span::Span;

use crate::ty::{DisplayCx, Ty};

/// The function a call or method call goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Callee {
    /// A function written in Xur, `impl` functions included.
    Fn(DefId),
    Native(NativeFnId),
}

/// A resolved method call: what it calls and its signature with the
/// receiver's type arguments filled in, e.g. `unwrap` on `Option<str>`
/// returning `str`.
#[derive(Debug, Clone, PartialEq)]
pub struct MethodRes {
    pub callee: Callee,
    pub receiver: Ty,
    /// The parameters after the receiver.
    pub params: Vec<Ty>,
    /// Their names, where known; may be shorter than `params`.
    pub param_names: Vec<String>,
    pub ret: Ty,
}

/// A mistake the types show: something the program does that can't work
/// for the values it does it to.
#[derive(Debug, Clone, PartialEq)]
pub struct TypeError {
    pub span: Span,
    pub kind: TypeErrorKind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TypeErrorKind {
    /// A value of type `found` where the program wrote `expected`: an
    /// argument, a returned value, a field, or a variable's value.
    Mismatch { expected: Ty, found: Ty },
    /// `receiver.name(..)` where values of type `receiver` have no such
    /// method.
    NoMethod { receiver: Ty, name: String },
    /// `base.name` where values of type `base` have no such field.
    NoField { base: Ty, name: String },
    /// A call of `callee` with `found` arguments, which takes from `min` to
    /// `max` (no limit if `None`).
    ArgCount {
        callee: String,
        min: usize,
        max: Option<usize>,
        found: usize,
    },
    /// A call of a value of type `callee`, which isn't a function.
    NotCallable { callee: Ty },
}

impl TypeErrorKind {
    /// What went wrong, in a sentence.
    pub fn message(&self, cx: &DisplayCx<'_>) -> String {
        match self {
            TypeErrorKind::Mismatch { expected, found } => format!(
                "expected `{}`, found `{}`",
                expected.display(cx),
                found.display(cx)
            ),
            TypeErrorKind::NoMethod { receiver, name } => {
                format!("no method `{name}` on `{}`", receiver.display(cx))
            }
            TypeErrorKind::NoField { base, name } => {
                format!("no field `{name}` on `{}`", base.display(cx))
            }
            TypeErrorKind::ArgCount {
                callee,
                min,
                max,
                found,
            } => {
                let takes = match max {
                    Some(max) if max == min => arguments(*min),
                    Some(max) => format!("{min} to {max} arguments"),
                    None => format!("at least {}", arguments(*min)),
                };
                let given = match found {
                    1 => "1 was given".to_owned(),
                    n => format!("{n} were given"),
                };
                format!("`{callee}` takes {takes} but {given}")
            }
            TypeErrorKind::NotCallable { callee } => {
                format!("a value of type `{}` can't be called", callee.display(cx))
            }
        }
    }

    /// The types in the error, to resolve once inference is done.
    pub(crate) fn types_mut(&mut self) -> Vec<&mut Ty> {
        match self {
            TypeErrorKind::Mismatch { expected, found } => vec![expected, found],
            TypeErrorKind::NoMethod { receiver: ty, .. }
            | TypeErrorKind::NoField { base: ty, .. }
            | TypeErrorKind::NotCallable { callee: ty } => vec![ty],
            TypeErrorKind::ArgCount { .. } => Vec::new(),
        }
    }
}

fn arguments(n: usize) -> String {
    match n {
        1 => "1 argument".to_owned(),
        n => format!("{n} arguments"),
    }
}

/// The types of every expression and pattern of the program, and what
/// each method call resolves to. No [`Ty::Var`] is left in them.
#[derive(Debug, Default)]
pub struct TypeckResults {
    pub expr: HashMap<NodeId, Ty>,
    pub pat: HashMap<NodeId, Ty>,
    /// By the `MethodCall` expression's id.
    pub methods: HashMap<NodeId, MethodRes>,
    pub errors: Vec<TypeError>,
}

impl TypeckResults {
    pub fn expr_ty(&self, id: NodeId) -> Option<&Ty> {
        self.expr.get(&id)
    }

    pub fn pat_ty(&self, id: NodeId) -> Option<&Ty> {
        self.pat.get(&id)
    }

    pub fn method(&self, id: NodeId) -> Option<&MethodRes> {
        self.methods.get(&id)
    }

    pub(crate) fn extend(&mut self, other: TypeckResults) {
        self.expr.extend(other.expr);
        self.pat.extend(other.pat);
        self.methods.extend(other.methods);
        self.errors.extend(other.errors);
    }
}
