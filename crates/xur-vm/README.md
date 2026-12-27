# xur-vm

[![crates.io](https://img.shields.io/crates/v/xur-vm)](https://crates.io/crates/xur-vm)
[![docs.rs](https://img.shields.io/docsrs/xur-vm)](https://docs.rs/xur-vm)
[![license](https://img.shields.io/crates/l/xur-vm)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The bytecode interpreter of the [Xur](https://github.com/pigeonhands/xur)
language.

A `Vm` owns a resolved program and the registry of native functions it can
call. It lowers each function to bytecode the first time it is called, runs
`main` or any function by name, and lets native code call back into scripts
from any thread. `VmOptions` sets the output streams, the call-depth limit
and an optional instruction budget; an `InterruptHandle` stops a running
program from another thread. With the `jit` feature, hot numeric and
recursive functions are compiled to native code, and a hot loop while it is
running. With `jit-background` too,
`Vm::set_jit_thread` moves that compiling to a thread of the VM's own, so no
call waits for it.

## Usage

```rust
use std::path::Path;
use std::sync::Arc;

use xur_resolve::Program;
use xur_runtime::{RuntimeErrorKind, Value};
use xur_span::MemoryFileLoader;
use xur_vm::{Vm, VmOptions};

let source = "
    fn double(x: i64) -> i64 { x * 2 }
    fn spin() { loop {} }
    fn main() -> i64 { double(21) }";
let registry = Arc::new(xur_std::registry());
let (program, diags) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Arc::clone(&registry)),
    Some(xur_std::PRELUDE),
)
.unwrap();
assert!(diags.is_empty());

let mut options = VmOptions::default();
// Stop a program that runs away instead of waiting for it.
options.instruction_budget = Some(100_000);
let vm = Vm::with_options(program, registry, options).unwrap();
assert_eq!(vm.run_main().unwrap(), Value::int(42));

let doubled = vm.call_fn("double", vec![Value::int(4)]).unwrap();
assert_eq!(doubled.unwrap(), Value::int(8));

let stopped = vm.call_fn("spin", Vec::new()).unwrap().unwrap_err();
assert_eq!(stopped.kind(), RuntimeErrorKind::Interrupted);
```

Part of the [Xur](https://github.com/pigeonhands/xur) workspace; the `xur`
crate re-exports it.
