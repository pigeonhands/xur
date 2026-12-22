use xur_span::{Ident, Span};

use crate::{BinOp, Block, FnDecl, Lit, NodeId, Pat, Path, PathSegment, Precedence, Ty, UnOp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expr {
    /// Identifies the expression, e.g. to record its inferred type.
    pub id: NodeId,
    pub kind: ExprKind,
    pub span: Span,
}

impl Expr {
    /// How tightly this expression binds, used to decide where parentheses
    /// are needed.
    pub fn precedence(&self) -> Precedence {
        match &self.kind {
            ExprKind::Closure(_) | ExprKind::Break(_) | ExprKind::Ret(_) => Precedence::Jump,
            ExprKind::Assign(..) | ExprKind::AssignOp(..) => Precedence::Assign,
            ExprKind::Range(..) => Precedence::Range,
            ExprKind::Binary(op, ..) => op.kind.precedence(),
            ExprKind::Unary(..) | ExprKind::Deref(_) => Precedence::Prefix,
            ExprKind::Lit(_)
            | ExprKind::Path(_)
            | ExprKind::Paren(_)
            | ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::Map(_)
            | ExprKind::Call(..)
            | ExprKind::MethodCall(_)
            | ExprKind::Struct(_)
            | ExprKind::Record(_)
            | ExprKind::Field(..)
            | ExprKind::Try(_)
            | ExprKind::Index(..)
            | ExprKind::Block(_)
            | ExprKind::If(..)
            | ExprKind::Match(..)
            | ExprKind::ForLoop { .. }
            | ExprKind::While(..)
            | ExprKind::Loop(_)
            | ExprKind::Continue
            | ExprKind::Cast(..)
            | ExprKind::Is(..)
            | ExprKind::TypeLiteral(_)
            | ExprKind::Err => Precedence::Unambiguous,
        }
    }

    /// Whether this expression ends in a block, so that as a statement it
    /// needs no trailing `;` (rustc's `expr_requires_semi_to_be_stmt`).
    pub fn is_block_like(&self) -> bool {
        matches!(
            self.kind,
            ExprKind::Block(_)
                | ExprKind::If(..)
                | ExprKind::Match(..)
                | ExprKind::ForLoop { .. }
                | ExprKind::While(..)
                | ExprKind::Loop(_)
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExprKind {
    /// `1`, `"text"`, `true`
    Lit(Lit),
    /// `x`, `std::io`, `type_name::<T>`
    Path(Path),
    /// `(expr)`, kept so the tree records exactly what was written.
    Paren(Box<Expr>),
    /// `(a, b)`; `()` is the unit value.
    Tuple(Vec<Expr>),
    /// `[a, b, c]`
    List(Vec<Expr>),
    /// `#{k: v, k2: v2}`
    Map(Vec<(Expr, Expr)>),
    /// `-x`, `!x`
    Unary(UnOp, Box<Expr>),
    /// `a + b`
    Binary(BinOp, Box<Expr>, Box<Expr>),
    /// `place = value`; the span is that of the `=`.
    Assign(Box<Expr>, Box<Expr>, Span),
    /// `place += value` and the other compound assignments: `place` is
    /// evaluated once, combined with `value` by the operator and stored
    /// back. The operator's span is that of the whole `+=`.
    AssignOp(BinOp, Box<Expr>, Box<Expr>),
    /// `a..b`, `a..`, `..b`, `a..=b`
    Range(Option<Box<Expr>>, Option<Box<Expr>>, RangeLimits),
    /// `callee(args)`
    Call(Box<Expr>, Vec<Expr>),
    /// `receiver.method(args)`
    MethodCall(Box<MethodCall>),
    /// `Point { x: 1, y }`
    Struct(Box<StructExpr>),
    /// `@{ a: 10, name: "text" }`
    Record(Vec<ExprField>),
    /// `expr.field`
    Field(Box<Expr>, Ident),
    /// `*expr`, pointer dereference.
    Deref(Box<Expr>),
    /// `expr?`
    Try(Box<Expr>),
    /// `list[index]`
    Index(Box<Expr>, Box<Expr>),
    /// `{ ... }`
    Block(Box<Block>),
    /// `if cond { ... } else ...`; the else branch is a block or another `if`.
    If(Box<Expr>, Box<Block>, Option<Box<Expr>>),
    /// `match scrutinee { arms }`
    Match(Box<Expr>, Vec<Arm>),
    /// `for pat in iter { body }`
    ForLoop {
        pat: Box<Pat>,
        iter: Box<Expr>,
        body: Box<Block>,
    },
    /// `while cond { body }`
    While(Box<Expr>, Box<Block>),
    /// `loop { body }`
    Loop(Box<Block>),
    /// `|params| body`
    Closure(Box<Closure>),
    /// `break`, `break value`
    Break(Option<Box<Expr>>),
    /// `continue`
    Continue,
    /// `return`, `return value`
    Ret(Option<Box<Expr>>),
    /// `expr as Type`
    Cast(Box<Expr>, Ty),
    /// `expr is Pattern`
    Is(Box<Expr>, Box<Pat>),
    /// A type used as a value: `u32`, `fn(u32) -> str`.
    TypeLiteral(Ty),
    /// An expression that failed to parse; the error has already been reported.
    Err,
}

/// A struct literal, `Point { x: 1, y }`, for a struct or variant with
/// named fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructExpr {
    pub path: Path,
    pub fields: Vec<ExprField>,
}

/// `name: expr` in a struct literal. In the shorthand `name`, `expr` is a
/// path to the variable of the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExprField {
    pub ident: Ident,
    pub expr: Expr,
    pub shorthand: bool,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodCall {
    /// The method name, with any turbofish: `parse::<u32>`.
    pub seg: PathSegment,
    pub receiver: Expr,
    pub args: Vec<Expr>,
    /// From the method name to the closing `)`.
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    /// Parameters without a written type get [`TyKind::Infer`](crate::TyKind::Infer).
    pub decl: FnDecl,
    pub body: Box<Expr>,
    /// The `|params| -> ret` part.
    pub decl_span: Span,
}

/// `pat => body`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arm {
    pub pat: Pat,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeLimits {
    /// `a..b`
    HalfOpen,
    /// `a..=b`
    Closed,
}
