# xur-types

[![crates.io](https://img.shields.io/crates/v/xur-types)](https://crates.io/crates/xur-types)
[![docs.rs](https://img.shields.io/docsrs/xur-types)](https://docs.rs/xur-types)
[![license](https://img.shields.io/crates/l/xur-types)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Static type inference for the [Xur](https://github.com/pigeonhands/xur)
language.

Xur checks types as values arrive at runtime, so a program needs no static
types to run. This crate infers them for tools: every expression and
pattern gets a type, and where the program writes a type, a value that
cannot be one is reported.

## Usage

```rust
use std::path::Path;
use std::sync::Arc;

use xur_resolve::{ItemIndex, Program};
use xur_span::MemoryFileLoader;
use xur_types::DisplayCx;

let source = "fn greeting() { \"hello\" }\nfn main() { let text = greeting(); }";
let registry = Arc::new(xur_std::registry());
let (program, diags) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Arc::clone(&registry)),
    Some(xur_std::PRELUDE),
)
.unwrap();
assert!(diags.is_empty());

let items = ItemIndex::new(&program);
let types = xur_types::check_program(&program, &items, &registry);
assert!(types.errors.is_empty());

// The type of the variable `text`, which the program never writes.
let resolutions = program.resolutions();
let (&binding, _) = resolutions
    .locals
    .iter()
    .find(|(_, name)| name.name.as_str() == "text")
    .unwrap();
let cx = DisplayCx {
    resolutions,
    registry: &registry,
};
let ty = types.pat_ty(binding).unwrap();
assert_eq!(ty.display(&cx).to_string(), "str");
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
