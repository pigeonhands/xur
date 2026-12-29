# xur-std

[![crates.io](https://img.shields.io/crates/v/xur-std)](https://crates.io/crates/xur-std)
[![docs.rs](https://img.shields.io/docsrs/xur-std)](https://docs.rs/xur-std)
[![license](https://img.shields.io/crates/l/xur-std)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The standard library of the [Xur](https://github.com/pigeonhands/xur)
language: `std`, written in Rust and registered like any other native module.

- `registry()` is a registry holding `std` alone; `register(&registry)` adds it
  to one of your own.
- `PRELUDE` is the part written in Xur (`Option`, `Result` and their methods),
  which a program is loaded with.
- `module_feature(path)` names the cargo feature a module needs.

The modules, with every function, are in the man pages under
[`doc/man/man7`](https://github.com/pigeonhands/xur/tree/master/doc/man/man7),
and `xur debug api` lists those of a build.

## Usage

```rust
use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::Value;
use xur_span::MemoryFileLoader;
use xur_vm::{Vm, VmOptions};

let source = r#"
    use std::math;
    fn main() -> f64 { math::sqrt(geo::area(3.0, 12.0)) }"#;

// `std`, and a module of the host's own beside it.
let registry = xur_std::registry();
registry
    .module("geo")
    .function("area", |width: f64, height: f64| width * height);
let registry = Arc::new(registry);

let (program, diagnostics) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Arc::clone(&registry)),
    Some(xur_std::PRELUDE),
)
.unwrap();
assert!(diagnostics.is_empty());
let vm = Vm::with_options(program, registry, VmOptions::default()).unwrap();
assert_eq!(vm.run_main().unwrap(), Value::float(6.0));
```

## Features

The language's own modules (`std::io`, `std::fmt`, `std::math`, `std::mem`,
`std::reflect`, `std::jit`, ...) are always there — though `std::jit` only does
anything in a VM built with the engine's `jit` feature (otherwise it reports no
compiler). The rest are features, all on by default except the two
`re-dotnet-obf-*` ones:

- `os`: files, processes, the environment, sockets, threads, time, logging,
  pointers, raw memory and native libraries, each also a feature of its own
  (`fs`, `process`, `env`, `net`, `thread`, `time`, `log`, `ptr`, `mem-native`,
  `mem-scan`, `native`).
- `cli`, `http`, `regex`, `datetime`, `json`, `gui`, `random`, `hash`,
  `rust_decimal`.
- `re`: the reverse engineering modules, each also a `re-*` feature.
- `re-dotnet-obf-integrity`, `re-dotnet-obf-signing`: the obfuscator's
  protections that need cryptography.

The [project README](https://github.com/pigeonhands/xur#feature-flags) has the
table of features, modules and the crates behind them. A host without an
operating system turns the defaults off and registers its own versions of what
it can provide:

```toml
[dependencies]
xur-std = { version = "0.3", default-features = false, features = ["json", "regex"] }
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
