# xur-ast

[![crates.io](https://img.shields.io/crates/v/xur-ast)](https://crates.io/crates/xur-ast)
[![docs.rs](https://img.shields.io/docsrs/xur-ast)](https://docs.rs/xur-ast)
[![license](https://img.shields.io/crates/l/xur-ast)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The syntax tree of the [Xur](https://github.com/pigeonhands/xur) language.

Every node pairs a `kind` with the span it was parsed from; nodes that
later stages record facts about carry a `NodeId`. `xur-parser` builds the
tree, and `visit::Visitor` walks it.

## Usage

```rust
use xur_ast::visit::{self, Visitor};
use xur_ast::{Expr, ExprKind, Lit, LitKind, NodeIdGen};
use xur_span::Span;

/// Counts the calls in whatever it visits.
struct CallCounter(usize);

impl<'ast> Visitor<'ast> for CallCounter {
    fn visit_expr(&mut self, expr: &'ast Expr) {
        if let ExprKind::Call(..) = expr.kind {
            self.0 += 1;
        }
        visit::walk_expr(self, expr);
    }
}

// The tree of `1(1(), 1)`, built by hand; the parser builds real ones.
let mut node_ids = NodeIdGen::default();
let mut expr = |kind| Expr {
    id: node_ids.next_id(),
    kind,
    span: Span::new(0, 0),
};
let one = || {
    ExprKind::Lit(Lit {
        kind: LitKind::Int(1),
        span: Span::new(0, 0),
    })
};
let inner_call = ExprKind::Call(Box::new(expr(one())), Vec::new());
let arguments = vec![expr(inner_call), expr(one())];
let callee = Box::new(expr(one()));
let outer_call = expr(ExprKind::Call(callee, arguments));

let mut counter = CallCounter(0);
counter.visit_expr(&outer_call);
assert_eq!(counter.0, 2);
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
