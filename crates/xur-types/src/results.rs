//! What inference found, keyed by AST node.

use std::collections::HashMap;

use xur_ast::NodeId;
use xur_resolve::{DefId, NativeFnId};
use xur_span::Span;

use crate::ty::Ty;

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
