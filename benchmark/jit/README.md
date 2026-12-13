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
  compiles to a guarded native `srem` instead of falling back.
- `fib_{jit,interp}.xur` — recursive Fibonacci: a *call-bound* workload.

Both halves of each pair print the same result; only the time differs.

## Result (this machine)

| case  | iters/arg | JIT (native) | interpreter | speedup |
|-------|-----------|-------------:|------------:|--------:|
| `loop`| 200M      |       ~0.2 s |      ~27 s  | **~140×** |
| `mod` | 200M      |       ~2.2 s |      ~25 s  | **~11×**  |
| `fib` | fib(35)   |       ~6.3 s |      ~6.6 s | ~1× (see below) |

The `loop` case compiles fully to native code: the dispatch loop, register
moves, and i64 arithmetic all disappear. `mod` wins less because integer `%`
is intrinsically expensive (a native `srem` plus the zero/overflow guards that
reproduce the interpreter's semantics), but it is still a large win.

`fib` is ~flat, and that is the honest, expected result of how calls compile
today: a compiled `Call` goes through a **trampoline** that re-enters the VM's
own dispatch (`call_fn`) per call — marshalling the arguments, setting up a
frame, and checking the depth guard. For a call-bound function like `fib`,
that per-call overhead is nearly all of the cost, and the native body only
replaces the handful of arithmetic instructions between calls. So compiling
calls is about **coverage** — functions that *contain* calls now compile at
all, instead of the whole function falling back — not yet about call speed.
The win for call-bound code needs native-to-native direct calls (a Cranelift
`call` to the compiled callee with arguments kept in registers, no VM
re-entry), which is the next step.

The JIT now compiles integer arithmetic (`+ - * / %`), bitwise ops, shifts,
comparisons, control flow, and direct calls to statically-known functions
(including recursion). Floats and heap values still interpret.
