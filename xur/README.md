# xur

[![crates.io](https://img.shields.io/crates/v/xur)](https://crates.io/crates/xur)
[![docs.rs](https://img.shields.io/docsrs/xur)](https://docs.rs/xur)
[![license](https://img.shields.io/crates/l/xur)](https://github.com/pigeonhands/xur/blob/master/LICENSE-MIT)

The [Xur](https://github.com/pigeonhands/xur) programming language: a small
scripting language for reverse engineering and binary tooling, with an
interpreter and a `std` library covering processes, PE/ELF images, x86, and
.NET assemblies.

This crate is both the `xur` command-line tool and a library that re-exports the
workspace members, so an embedder can depend on the single `xur` crate instead
of each member separately.

## Command line

```sh
cargo install xur
xur run script.xur
```

| Command | Does |
| --- | --- |
| `xur run [--no-trace] [--jit-events] [--checked [--strict]] [--entry <fn>] [file] [args...]` | Runs a program's `main` (or the function named by `--entry`). `file` is a `.xur` file, a directory (its `main.xur`), or `-` for stdin. Ctrl-C stops the program with an error. |
| `xur check [--strict] [file]` | Type-checks a program without running it. |
| `xur repl` | An interactive read-eval-print loop. |
| `xur lsp [--stdio]` | The language server, over stdio. |
| `xur debug tokens\|ast\|resolve\|bytecode <file>` | Prints the output of one compiler stage. |
| `xur debug api [--json]` | Lists every native module of the build with its functions and types. |
| `xur debug jit [--fn <path>] [--ir] <file>` | What the JIT would do with each function, and why. |
| `xur stub launch\|launch-options\|examples` | Starts a game with the stub in it, prints the line to give Steam, and lists the example scripts. |
| `xur stub inject\|path\|generate-proxy\|add-needed` | Gets the stub into another process. |

`man xur` (`doc/man/man1/xur.1`) describes each in full.

## Library

```rust
use std::path::Path;
use std::sync::Arc;

use xur::resolve::Program;
use xur::runtime::Value;
use xur::span::MemoryFileLoader;
use xur::vm::{Vm, VmOptions};

let source = "fn main() -> i64 { [1, 2, 3].map(|n| n * n).sum() }";
let registry = Arc::new(xur::std::registry());
let (program, diagnostics) = Program::load(
    Path::new("main.xur"),
    Box::new(MemoryFileLoader::new([("main.xur", source)])),
    Box::new(Arc::clone(&registry)),
    Some(xur::std::PRELUDE),
)
.unwrap();
assert!(diagnostics.is_empty());
let vm = Vm::with_options(program, registry, VmOptions::default()).unwrap();
assert_eq!(vm.run_main().unwrap(), Value::int(14));
```

Each member crate is re-exported under a short name (the `xur-` prefix stripped),
behind a feature of that name:

| Re-export | Crate | Feature |
| --- | --- | --- |
| `xur::ast` | xur-ast | `ast` |
| `xur::bytecode` | xur-bytecode | `bytecode` |
| `xur::errors` | xur-errors | `errors` |
| `xur::parser` | xur-parser | `parser` |
| `xur::resolve` | xur-resolve | `resolve` |
| `xur::runtime` | xur-runtime | `runtime` |
| `xur::span` | xur-span | `span` |
| `xur::std` | xur-std | `std` |
| `xur::types` | xur-types | `types` |
| `xur::vm` | xur-vm | `vm` |

## Features

| Feature | Enables |
| --- | --- |
| `cli` *(default)* | The command-line binary: every member crate, the binary-only dependencies, and `xur-std`'s full default feature set. |
| `lsp-stub` *(default)* | `xur lsp` also knows the stub's modules (`std::stub::*`). Links the game-hooking stack the stub uses. |
| `wasm` | A wasm-friendly interpreter: the full pipeline plus the portable `xur-std` modules (`regex`, `json`, `http-api`, `hash`, `rust_decimal`, `random`, `datetime`, `re-asm`, `re-demangle`, `re-image`, `re-dotnet`, `re-dotnet-il2cpp`, `re-dotnet-vm`, `re-dotnet-obf`, `re-dotnet-deob`, `re-dotnet-nuget`) with `xur-std`'s defaults off: no OS or GUI modules, HTTP through a transport the host sets, and none of the CLI's dependencies. |
| `jit` | The opt-in Cranelift JIT (pulls in `xur-vm/jit` + cranelift). Functions marked `#[jit(...)]` compile to native code; off by default (heavy dependency). |
| `jit-background` | With `jit`: `XUR_JIT=background` compiles hot functions on a thread of their own, so no call waits for the compiler. |
| `profiling` | An in-process CPU profiler (`pprof`); set `XUR_PROFILE=<path>` to write a flamegraph/self-time report for a run. |
| `ast`, `bytecode`, `errors`, `parser`, `resolve`, `runtime`, `span`, `std`, `types`, `vm` | Re-export just that one member crate. |

`xur-std`'s own features pass through this crate (each also enables `std`): `os`,
`http`, `regex`, `datetime`, `json`, `gui`, `random`, `hash`, `re`, `re-image`,
`re-proc`, `re-asm`, `re-dotnet`, `re-dotnet-il2cpp`, `re-dotnet-runtime`,
`re-dotnet-vm`, `re-dotnet-obf`, `re-dotnet-obf-integrity`,
`re-dotnet-obf-signing`, `re-dotnet-deob`, `re-dotnet-nuget`, `re-demangle`. So an embedder compiles only what it needs:

```toml
# Only the .NET assembly reader and the pipeline to run scripts that use it:
xur = { version = "0.3", default-features = false, features = [
    "parser", "resolve", "runtime", "vm", "re-dotnet",
] }

# A wasm interpreter:
xur = { version = "0.3", default-features = false, features = ["wasm"] }
```

See the [project README](https://github.com/pigeonhands/xur) for the language and
standard-library documentation.
