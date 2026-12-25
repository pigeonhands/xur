# xur-runtime

[![crates.io](https://img.shields.io/crates/v/xur-runtime)](https://crates.io/crates/xur-runtime)
[![docs.rs](https://img.shields.io/docsrs/xur-runtime)](https://docs.rs/xur-runtime)
[![license](https://img.shields.io/crates/l/xur-runtime)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The part of [Xur](https://github.com/pigeonhands/xur) that Rust code talks
to: the values a program works with, the registry of functions and types
implemented in Rust, and the conversions between Rust values and Xur values.

- `Value` is a Xur value. Lists, maps, byte buffers and native objects are
  shared and mutable; everything else is immutable. Values are `Send + Sync`.
- `Registry` holds native modules. Any `Fn(A, B, ..) -> R` whose argument
  and return types implement [`facet::Facet`](https://facet.rs) can be
  registered as a function, and a `#[derive(Facet)]` type as a type whose
  values live in Xur as the Rust value itself, with methods.
- `convert` turns Rust values into Xur values and back by walking their
  facet shapes; `marshal` has the argument and return types for what a
  shape cannot express (`XurList`, `XurFn`, `Opt`, `Raise`, `OneOf`, ...).
- `RuntimeError` is what a native function raises, with a `RuntimeErrorKind`.
- `Context` is what a native function can ask of the running program. The
  interpreter (`xur-vm`) implements it; the standard library (`xur-std`) is
  an ordinary client of the registry.

## Usage

```toml
[dependencies]
xur-runtime = { version = "0.2", features = ["testing"] }
facet = "=0.50.0-rc.7"
```

Register a module with a function and a type, then call them. A script
would write `demo::double(21)`, `demo::Counter::new()` and `counter.add(5)`;
here `TestCx` (the `testing` feature) stands in for the interpreter, which is
how native functions are unit-tested.

```rust
use facet::Facet;
use xur_runtime::testing::{TestCx, fn_id};
use xur_runtime::{Registry, Value};

/// A running total.
#[derive(Facet, Clone)]
struct Counter {
    total: i64,
}

let registry = Registry::new();
let mut demo = registry.module("demo");
demo.function("double", |n: i64| n * 2);
demo.ty::<Counter>()
    .function("new", || Counter { total: 0 })
    .method("total", |counter: &Counter| counter.total)
    .method_mut("add", |counter: &mut Counter, n: i64| counter.total += n);

let mut cx = TestCx::with_minimal_prelude(&registry);
let double = fn_id(&registry, "demo::double");
assert_eq!(cx.call(double, &[Value::int(21)]), Ok(Value::int(42)));

// The counter is one Rust value, shared: `add` changes it in place.
let counter = cx.call(fn_id(&registry, "demo::Counter::new"), &[]).unwrap();
let add = fn_id(&registry, "demo::Counter::add");
cx.call(add, &[counter.clone(), Value::int(5)]).unwrap();
let total = fn_id(&registry, "demo::Counter::total");
assert_eq!(cx.call(total, &[counter]), Ok(Value::int(5)));
```

To run whole programs against a registry, load one with `xur-resolve` and
run it with `xur-vm`, passing the registry to both.

## Features

- `testing`: `xur_runtime::testing`, a stand-in for the interpreter for
  unit-testing native functions.
- `serde`: `doc::DocTree` (a description of everything a registry provides)
  serializes, for tools that write the API docs out as JSON.

## License

MIT or Apache-2.0, at your option.
