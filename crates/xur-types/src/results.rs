//! What inference found, keyed by AST node.

use std::collections::HashMap;

use xur_ast::NodeId;
use xur_resolve::{DefId, NativeFnId, PrimTy};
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
#[non_exhaustive]
pub enum TypeErrorKind {
    /// A value of type `found` where the program wrote `expected`: an
    /// argument, a returned value, a field, or a variable's value.
    Mismatch { expected: Ty, found: Ty },
    /// A value of type `found` assigned to a variable without a written type,
    /// whose first value is of type `first`.
    ChangesType { first: Ty, found: Ty },
    /// `receiver.name(..)` where values of type `receiver` have no such
    /// method.
    NoMethod {
        receiver: Ty,
        name: String,
        /// The method with the closest name, if one is close.
        similar: Option<String>,
    },
    /// `base.name` where values of type `base` have no such field.
    NoField {
        base: Ty,
        name: String,
        /// The field with the closest name, if one is close.
        similar: Option<String>,
    },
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
    /// An untyped list (its items differ) where the program wrote the list
    /// type `expected`, which takes only lists of its element type.
    UntypedList { expected: Ty },
}

impl TypeErrorKind {
    /// What went wrong, in a sentence.
    pub fn message(&self, cx: &DisplayCx<'_>) -> String {
        match self {
            TypeErrorKind::Mismatch { expected, found }
            | TypeErrorKind::ChangesType {
                first: expected,
                found,
            } => format!(
                "expected `{}`, found `{}`",
                expected.display(cx),
                found.display(cx)
            ),
            TypeErrorKind::UntypedList { expected } => {
                format!("expected `{}`, found an untyped list", expected.display(cx))
            }
            TypeErrorKind::NoMethod { receiver, name, .. } => {
                format!("no method `{name}` on `{}`", receiver.display(cx))
            }
            TypeErrorKind::NoField { base, name, .. } => {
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

    /// What to point at the span with.
    fn label(&self, cx: &DisplayCx<'_>) -> String {
        match self {
            TypeErrorKind::Mismatch { found, .. } | TypeErrorKind::ChangesType { found, .. } => {
                format!("this is `{}`", found.display(cx))
            }
            TypeErrorKind::NoMethod { .. } => "unknown method".to_owned(),
            TypeErrorKind::NoField { .. } => "unknown field".to_owned(),
            TypeErrorKind::ArgCount { found, .. } => match found {
                1 => "called with 1 argument".to_owned(),
                n => format!("called with {n} arguments"),
            },
            TypeErrorKind::NotCallable { .. } => "not a function".to_owned(),
            TypeErrorKind::UntypedList { .. } => "its items are of different types".to_owned(),
        }
    }

    /// A hint at the fix, if there is one.
    fn note(&self, cx: &DisplayCx<'_>) -> Option<String> {
        match self {
            TypeErrorKind::ChangesType { first, found } => Some(changes_type_note(first, found)),
            TypeErrorKind::UntypedList { expected } => Some(format!(
                "convert it with `as {}`, which checks each item",
                expected.display(cx)
            )),
            TypeErrorKind::NoMethod {
                similar: Some(similar),
                ..
            } => Some(format!("a method with a similar name exists: `{similar}`")),
            TypeErrorKind::NoField {
                similar: Some(similar),
                ..
            } => Some(format!("a field with a similar name exists: `{similar}`")),
            TypeErrorKind::NoMethod { similar: None, .. }
            | TypeErrorKind::NoField { similar: None, .. }
            | TypeErrorKind::Mismatch { .. }
            | TypeErrorKind::ArgCount { .. }
            | TypeErrorKind::NotCallable { .. } => None,
        }
    }

    /// The types in the error, to resolve once inference is done.
    pub(crate) fn types_mut(&mut self) -> Vec<&mut Ty> {
        match self {
            TypeErrorKind::Mismatch { expected, found }
            | TypeErrorKind::ChangesType {
                first: expected,
                found,
            } => vec![expected, found],
            TypeErrorKind::NoMethod { receiver: ty, .. }
            | TypeErrorKind::NoField { base: ty, .. }
            | TypeErrorKind::NotCallable { callee: ty }
            | TypeErrorKind::UntypedList { expected: ty } => vec![ty],
            TypeErrorKind::ArgCount { .. } => Vec::new(),
        }
    }
}

/// How to let a variable hold a `found` after its first value, a `first`.
fn changes_type_note(first: &Ty, found: &Ty) -> String {
    let is_int = |ty: &Ty| matches!(ty, Ty::Prim(PrimTy::Int(_)));
    let is_float = |ty: &Ty| matches!(ty, Ty::Prim(PrimTy::Float(_)));
    if is_int(first) && is_float(found) {
        "a variable keeps the type of its first value: make that a float, as in `0.0`".to_owned()
    } else {
        "a variable keeps the type of its first value: `let` it again, or declare it `let x: _`"
            .to_owned()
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
    /// The return type inferred for each function that does not write one.
    pub fn_returns: HashMap<DefId, Ty>,
    /// The type of each constant without a written type.
    pub const_tys: HashMap<DefId, Ty>,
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
        self.fn_returns.extend(other.fn_returns);
        self.const_tys.extend(other.const_tys);
        self.errors.extend(other.errors);
    }
}

impl TypeckResults {
    /// The type errors as diagnostics of `level`, in source order. Errors in
    /// the prelude, which a program can't fix, are left out.
    pub fn diagnostics(
        &self,
        program: &xur_resolve::Program,
        natives: &dyn crate::NativeSignatures,
        level: xur_errors::Level,
    ) -> Vec<xur_errors::Diag> {
        let cx = DisplayCx {
            resolutions: program.resolutions(),
            natives,
        };
        let source_map = &program.krate.source_map;
        self.errors
            .iter()
            .filter(|error| source_map.lookup_file(error.span.start).name != PRELUDE_FILE)
            .map(|error| {
                let diag = xur_errors::Diag::new(level, error.kind.message(&cx), error.span)
                    .with_label(error.span, error.kind.label(&cx));
                match error.kind.note(&cx) {
                    Some(note) => diag.with_note(note),
                    None => diag,
                }
            })
            .collect()
    }
}

/// The name the prelude's source is loaded under.
const PRELUDE_FILE: &str = "<prelude>";
