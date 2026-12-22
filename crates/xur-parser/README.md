# xur-parser

[![crates.io](https://img.shields.io/crates/v/xur-parser)](https://crates.io/crates/xur-parser)
[![docs.rs](https://img.shields.io/docsrs/xur-parser)](https://docs.rs/xur-parser)
[![license](https://img.shields.io/crates/l/xur-parser)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The lexer and parser of the [Xur](https://github.com/pigeonhands/xur)
language: source text to an `xur-ast` tree.

Parsing always produces a tree. Where the source is wrong the tree has
error nodes and the problems come back as diagnostics, so tools can keep
working with the rest of the file.

## Usage

```rust
use xur_ast::{ItemKind, NodeIdGen};
use xur_parser::{Parser, parse_file};
use xur_span::SourceMap;

let mut source_map = SourceMap::new();
let file = source_map.add_file("main.xur", "fn double(x: i64) -> i64 { x * 2 }");

let mut node_ids = NodeIdGen::default();
let (module, diags) = parse_file(&file, &mut node_ids);
assert!(diags.is_empty());
let ItemKind::Fn(function) = &module.items[0].kind else {
    panic!("expected a function");
};
assert_eq!(function.ident.name.as_str(), "double");

// One piece of syntax at a time, and what is wrong with it.
let mut parser = Parser::new("total += ");
assert!(parser.parse_expr().is_err());
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
