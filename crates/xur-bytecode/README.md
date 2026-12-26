# xur-bytecode

[![crates.io](https://img.shields.io/crates/v/xur-bytecode)](https://crates.io/crates/xur-bytecode)
[![docs.rs](https://img.shields.io/docsrs/xur-bytecode)](https://docs.rs/xur-bytecode)
[![license](https://img.shields.io/crates/l/xur-bytecode)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The register-based bytecode of the [Xur](https://github.com/pigeonhands/xur)
language, and lowering to it.

Each function of a resolved program becomes a control-flow graph of basic
blocks over virtual registers. The interpreter runs that code and the JIT
compiles the same code. Lowering also reports the mistakes that are only
found there, such as a struct literal missing a field or `break` outside a
loop; the code of a mistake lowers to an instruction that raises the same
message if it is run.

## Usage

```rust
use std::path::Path;

use xur_bytecode::{
    ItemIndex, display_function, fold_copies, hoist_constants, lower, lower_program,
};
use xur_resolve::{DefKind, Namespace, Program, Res};
use xur_span::{MemoryFileLoader, Symbol};

let source = "
    struct Point { x: i64, y: i64 }
    fn double(n: i64) -> i64 { n * 2 }
    fn origin() -> Point { Point { x: 0 } }";
let (program, diags) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(xur_std::registry()),
    None,
)
.unwrap();
assert!(diags.is_empty());
let items = ItemIndex::new(&program);

// One function, as a VM lowers it the first time it is called.
let resolutions = program.resolutions();
let root = resolutions.module_def(program.krate.root);
let name = Symbol::intern("double");
let Some(Res::Def(DefKind::Fn, double)) = resolutions.lookup(root, Namespace::Value, name)
else {
    panic!("`double` is a function");
};
let (mut function, diags) = lower(&program, &items, double).unwrap();
assert!(diags.is_empty());
fold_copies(&mut function);
hoist_constants(&mut function);
println!("{}", display_function(&function, resolutions));

// Every function at once, for what is wrong with code that hasn't run.
let lowered = lower_program(&program, &items);
let messages: Vec<_> = lowered.diags.iter().map(|diag| diag.message.as_str()).collect();
assert_eq!(messages, ["missing field(s) `y`"]);
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
