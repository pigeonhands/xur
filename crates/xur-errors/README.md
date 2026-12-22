# xur-errors

[![crates.io](https://img.shields.io/crates/v/xur-errors)](https://crates.io/crates/xur-errors)
[![docs.rs](https://img.shields.io/docsrs/xur-errors)](https://docs.rs/xur-errors)
[![license](https://img.shields.io/crates/l/xur-errors)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Diagnostics for the [Xur](https://github.com/pigeonhands/xur) language.

Every stage of the compiler reports a problem as a `Diag`: a message, the
span it is about, labelled spans and notes. An `Emitter` renders
diagnostics with the source lines they point at.

## Usage

```rust
use xur_errors::{Diag, Emitter};
use xur_span::{SourceMap, Span};

let mut source_map = SourceMap::new();
source_map.add_file("main.xur", "let x = $;");

let diag = Diag::error("unexpected character `$`", Span::new(8, 9))
    .with_label(Span::new(8, 9), "not valid here")
    .with_note("remove it");
assert_eq!(diag.to_string(), "error: unexpected character `$`");

let rendered = Emitter::new(&source_map).render(&diag);
assert!(rendered.contains("main.xur:1:9"));
assert!(rendered.contains("not valid here"));
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
