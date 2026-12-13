# xur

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

## Library

```rust
use xur::{parser, resolve, runtime, vm, std as xur_std};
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
| `xur::vm` | xur-vm | `vm` |

## Features

| Feature | Enables |
| --- | --- |
| `cli` *(default)* | The command-line binary: every member crate, the binary-only dependencies, and `xur-std`'s full default feature set. |
| `wasm` | A wasm-friendly interpreter: the full pipeline plus the portable `xur-std` modules (`regex`, `json`, `hash`, `rust_decimal`, `random`, `datetime`, `re-asm`, `re-demangle`, `re-image`, `re-dotnet`) with `xur-std`'s defaults off, and none of the OS/GUI/HTTP, native RE backends, or CLI deps. |
| `jit` | The opt-in Cranelift JIT (pulls in `xur-vm/jit` + cranelift). Functions marked `#[jit(...)]` compile to native code; off by default (heavy dependency). |
| `profiling` | An in-process CPU profiler (`pprof`); set `XUR_PROFILE=<path>` to write a flamegraph/self-time report for a run. |
| `ast`, `bytecode`, `errors`, `parser`, `resolve`, `runtime`, `span`, `std`, `vm` | Re-export just that one member crate. |

`xur-std`'s own features pass through this crate (each also enables `std`): `os`,
`http`, `regex`, `datetime`, `json`, `gui`, `random`, `hash`, `re`, `re-image`,
`re-proc`, `re-asm`, `re-dotnet`, `re-dotnet-il2cpp`, `re-dotnet-runtime`,
`re-demangle`. So an embedder compiles only what it needs:

```toml
# Only the .NET assembly reader and the pipeline to run scripts that use it:
xur = { version = "0.1", default-features = false, features = [
    "parser", "resolve", "runtime", "vm", "re-dotnet",
] }

# A wasm interpreter:
xur = { version = "0.1", default-features = false, features = ["wasm"] }
```

See the [project README](https://github.com/pigeonhands/xur) for the language and
standard-library documentation.
