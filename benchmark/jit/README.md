# JIT demo

Tight i64 loops run as native (Cranelift JIT) vs interpreted code. Each pair of
scripts is identical except the `_jit` one marks `compute` with `#[jit(always)]`.
Build `xur` with the `jit` feature and run them:

```sh
(cd ../.. && cargo build --release -p xur --features jit)
./bench.sh
```

- `loop_{jit,interp}.xur` — wrapping `+`/`*` only (the pure integer kernel).
- `mod_{jit,interp}.xur` — the same loop with `%` (modular arithmetic), which
  now compiles to a guarded native `srem` instead of falling back.

Both halves of each pair print the same result; only the time differs.

## Result (200M iterations, this machine)

| case     | JIT (native) | interpreter | speedup |
|----------|-------------:|------------:|--------:|
| `loop`   |       ~0.2 s |      ~27 s  | **~140×** |
| `mod`    |       ~2.2 s |      ~25 s  | **~11×**  |

The loop compiles to native code: the dispatch loop, register moves, and i64
arithmetic all disappear. `mod` wins less because integer `%` is intrinsically
expensive (a native `srem` plus the zero/overflow guards that reproduce the
interpreter's semantics), but it is still a large, bit-for-bit-identical win.

The JIT now compiles integer arithmetic (`+ - * / %`), bitwise ops, shifts,
comparisons, and control flow. Calls, floats, and heap values still interpret.
