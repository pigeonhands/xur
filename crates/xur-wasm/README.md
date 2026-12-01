# xur-wasm

Xur in the browser. A `Session` owns an in-memory filesystem and runs
programs against it, with xur-std built without its host-OS modules and
these registered in their place:

- `std::fs` (and the filesystem half of `std::path`) over the in-memory
  filesystem, which is also the loader `std::import` reads from
- `std::time` (via `web-time`) and `std::log` (to the run's stderr)
- `web`: builds HTML fragments (`row`, `col`, `grid`, `card`, `table`,
  `kv`, `hexdump`, `download`, …) and collects what `web::show` renders

On `wasm32` it exports a wasm-bindgen class, `XurSession`: `put`, `get`,
`delete`, `list`, `run`, `tokens`, `ast`, `bytecode`, `modules`, `version`.
Everything else is plain Rust and tested natively.

## Using it

wasm-bindgen exports from a dependency end up in the final module, so a
`cdylib` that re-exports this crate is enough:

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
xur-wasm = "0.1"
```

```rust
pub use xur_wasm::*;
```

Build for `wasm32-unknown-unknown` with these flags (e.g. in
`.cargo/config.toml`):

```toml
[target.wasm32-unknown-unknown]
rustflags = [
    # The interpreter recurses on the native stack; 1 MiB is far too small.
    "-C", "link-arg=-zstack-size=16777216",
    # getrandom 0.3 needs its JS backend picked explicitly.
    "--cfg", 'getrandom_backend="wasm_js"',
]
```

then run `wasm-bindgen --target web` on the output. xur.sh
(<https://xur.sh>) is built this way.
