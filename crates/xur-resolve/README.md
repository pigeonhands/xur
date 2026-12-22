# xur-resolve

[![crates.io](https://img.shields.io/crates/v/xur-resolve)](https://crates.io/crates/xur-resolve)
[![docs.rs](https://img.shields.io/docsrs/xur-resolve)](https://docs.rs/xur-resolve)
[![license](https://img.shields.io/crates/l/xur-resolve)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

Module loading and name resolution for the
[Xur](https://github.com/pigeonhands/xur) language.

A `Program` is loaded from its root file together with every module it
imports or names in a `use` (`use ::shapes;` loads `shapes.xur` from the
project root; `use_path` has the rule), and each name in it is resolved
to a definition, a local variable or a builtin type. A program can grow
afterwards: `Program::import` loads more modules without disturbing what
is already resolved.

## Usage

```rust
use std::path::Path;

use xur_resolve::{NativeFnDecl, NativeFnId, NativeModule, Program};
use xur_span::MemoryFileLoader;

let files = [
    ("main.xur", "use ::shapes;\nfn main() { shapes::area(2) }"),
    ("shapes.xur", "pub fn area(side: i64) -> i64 { side * side }"),
];
// The native modules a program can name are described to the resolver; a
// runtime's registry does this for the whole standard library.
let std = NativeModule {
    name: "std".to_owned(),
    functions: vec![NativeFnDecl {
        name: "panic".to_owned(),
        id: NativeFnId(0),
        param_names: vec!["format".to_owned()],
    }],
    ..Default::default()
};
let (program, diags) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new(files)),
    Box::new(vec![std]),
    None,
)
.unwrap();
assert!(diags.is_empty());

// What the name written at a position means.
let root = program.krate.module(program.krate.root);
let position = root.ast.span.start + files[0].1.find("shapes::area").unwrap();
let resolutions = program.resolutions();
let name = resolutions.name_at(position).unwrap();
let res = resolutions.resolution_of(name.id).unwrap();
let meaning = resolutions.describe(res, &program.krate.source_map);
assert_eq!(meaning.as_deref(), Some("function shapes::area"));

// The file a `use` loaded, and the files that load a file.
let shapes = program.module_at(Path::new("shapes.xur")).unwrap();
assert!(root.uses.values().all(|used| used.module == shapes));
assert_eq!(program.importers_of(Path::new("shapes.xur")), [Path::new("main.xur")]);
assert_eq!(program.project_root(), Path::new(""));
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
