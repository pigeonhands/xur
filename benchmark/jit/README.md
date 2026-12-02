# JIT demo

A tight i64 loop run as native (Cranelift JIT) vs interpreted code. The two
scripts are identical except `loop_jit.xur` marks `compute` with
`#[jit(always)]`. Build `xur` with the `jit` feature and run both:

```sh
(cd ../.. && cargo build --release -p xur --features jit)
./bench.sh
```

Both print the same (wrapping) result; only the time differs.

## Result (200M iterations, this machine)

| build        | user CPU | vs interpreter |
|--------------|---------:|---------------:|
| JIT (native) |   ~0.2 s | **~140× faster** |
| interpreter  |  ~27 s   | 1× |

The loop compiles to native code: the dispatch loop, register moves, and i64
arithmetic all disappear. This is the call-free integer case the JIT handles
today; functions with calls, division, or heap values still interpret.
