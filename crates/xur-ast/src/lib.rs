//! The Xur abstract syntax tree.
//!
//! Every node is a struct pairing a `kind` enum with the [`Span`] it was
//! parsed from, names are interned [`Ident`]s, and recursive children are
//! boxed. Nodes that later stages attach facts to carry a [`NodeId`],
//! unique among everything one [`NodeIdGen`] numbered.
//!
//! The tree is close to the source: parentheses are kept
//! ([`ExprKind::Paren`]) and a compound assignment is one node
//! ([`ExprKind::AssignOp`]). The parser rewrites three things, so a tree
//! does not always print back as written:
//!
//! * `if let P = e { a } else { b }` is a `match` on `e` with two arms;
//! * a `-` directly before an integer or float literal is part of the
//!   literal ([`LitKind::Int`] is signed), not a negation of it;
//! * a `self` parameter is the parameter `self: Self`.
//!
//! Macro expansion adds the items a macro generates to the module they are
//! for; they are ordinary nodes whose spans point into the generated text.
//!
//! [`visit`] walks a tree.
//!
//! [`Span`]: xur_span::Span
//! [`Ident`]: xur_span::Ident

mod attr;
mod expr;
mod item;
mod lit;
mod node_id;
mod op;
mod pat;
mod path;
mod stmt;
mod ty;
pub mod visit;

pub use attr::{Attribute, MetaItem, MetaItemInner, MetaItemKind};
pub use expr::{Arm, Closure, Expr, ExprField, ExprKind, MethodCall, RangeLimits, StructExpr};
pub use item::{
    ConstItem, EnumDef, FieldDef, FileBase, Fn, FnDecl, FnRetTy, GenericParam, Generics, Impl,
    Item, ItemKind, Module, Param, UseBase, UseTree, Variant, VariantData, Visibility,
};
pub use lit::{Lit, LitKind};
pub use node_id::{NodeId, NodeIdGen};
pub use op::{BinOp, BinOpKind, Fixity, Precedence, UnOp};
pub use pat::{Pat, PatField, PatKind};
pub use path::{GenericArgs, Path, PathSegment};
pub use stmt::{Block, Local, Stmt, StmtKind};
pub use ty::{Ty, TyKind};

/// Compiles the examples of the README as tests.
#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct ReadmeExamples;
