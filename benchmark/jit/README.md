# JIT benchmarks

Tight loops run as native code (the Cranelift JIT) and interpreted. The two
scripts of a pair are the same program, except that the `_jit` one marks its
function `#[jit(always)]`. Build `xur` with the `jit` feature and run them all:

```sh
(cd ../.. && cargo build --release -p xur --features jit)
./bench.sh
```

- `loop_{jit,interp}.xur` — wrapping `+`/`*` only (the pure integer kernel).
- `mod_{jit,interp}.xur` — the same loop with `%` (modular arithmetic), which
  compiles to a guarded native `srem`.
- `fib_{jit,interp}.xur` — recursive Fibonacci: a *call-bound* workload.
- `float_{jit,interp}.xur` — a tight f64 loop (native SSE arithmetic).
- `float_call_{jit,interp}.xur` — a tight f64 loop whose body *calls* an f64
  helper: the per-iteration call is a direct native call passing/returning f64.
- `conv_{jit,interp}.xur` — int↔float conversions and float intrinsics
  (`to_float`/`sqrt`): native `fcvt`/`sqrt` instead of per-call method dispatch.
- `fmod_{jit,interp}.xur` — a loop using float `%` (a native helper call, since
  Cranelift has no `frem`).
- `for_{jit,interp}.xur` — a `for i in 0..n` loop, folded into a native counted
  loop (no heap range iterator, no `Next` per step).
- `strlen_{jit,interp}.xur` — a loop calling a *string method* (`s.len()`, a
  heap-receiver method dispatched through the VM) each iteration: a method-bound
  workload, the opposite extreme from `loop`.
- `chain_{jit,interp}.xur` — a loop chaining string methods
  (`s.to_upper().trim().len()`): each step makes an owned string.
- `cast_{jit,interp}.xur` — a loop doing an integer `as` cast each iteration
  (`(i % 256) as u8`, then `as i64`): the cast compiles to a checked native
  conversion.
- `concat_{jit,interp}.xur` — a loop concatenating strings with `+` (a heap
  operator dispatched to the VM): allocation-bound.
- `field_{jit,interp}.xur` — a loop reading numeric struct fields (each a
  `Field` dispatched to the VM) and summing them with native arithmetic:
  measures whether the surrounding native work offsets the per-read FFI cost.
- `index_{jit,interp}.xur` — the same shape but reading list elements by index
  (each an `Index` dispatched to the VM, operands marshalled as trampoline
  cells).
- `setfield_{jit,interp}.xur` — a loop assigning two fields of a local struct
  (each a `SetField` dispatched to the VM, which writes the field in place).
- `pointer_{jit,interp}.xur` — a loop reading and writing two fields of a struct
  in memory through a `*Ball`, one of them nested (each a load or a store).
- `strlit_{jit,interp}.xur` — a loop evaluating a string literal each
  iteration (the value shares the literal's text).
- `byteslit_{jit,interp}.xur` — a loop evaluating a 64-byte `b"..."` literal
  each iteration (a new buffer each time, copied from the literal's bytes).
- `slice_{jit,interp}.xur` — a loop slicing a list (`xs[1..5]`).
- `closure_{jit,interp}.xur` — a loop building a closure and passing it to
  `filter`. The closure's body is interpreted in both halves: `bench.sh` turns
  off the adaptive JIT, which is what compiles closures.
- `dyncall_{jit,interp}.xur` — a loop calling a function value it was given.
- `forc_{jit,interp}.xur` — a loop over the items of a list (`for x in xs`).

Both halves of each pair print the same result; only the time differs.

`bench.sh` sets `XUR_JIT=off`, which turns off only the adaptive JIT: the
`_interp` scripts stay interpreted and the `_jit` ones, marked
`#[jit(always)]`, still compile. A `xur` built without `--features jit` has
no JIT at all and runs both halves of a pair at the same speed.

The code is generated at Cranelift's `speed` optimisation level. Against its
unoptimised level that is about 3x on `mod`, 4.7x on `cast` and 25% on `loop`
and `for` (best of five runs each, on a machine busy with other work); the
cases bound by calls into the VM do not move.

## Results

One machine, a release build with thin LTO. The ratio is what to read; the times
are that machine's.

| case   | iters/arg | JIT (native) | interpreter | speedup |
|--------|-----------|-------------:|------------:|--------:|
| `loop` | 200M      |       ~0.2 s |      ~17 s  | **~86×**  |
| `mod`  | 200M      |       ~2.2 s |      ~20 s  | **~9×**   |
| `fib`  | fib(35)   |       ~0.14 s|      ~6 s   | **~42×**  |
| `float`| 200M      |       ~0.6 s |      ~26 s  | **~44×**  |
| `float_call`| 200M |       ~1.1 s |      ~51 s  | **~46×**  |
| `conv` | 50M       |       ~0.1 s |      ~49 s  | **~450×** |
| `fmod` | 50M       |       ~1.0 s |      ~28 s  | **~28×**  |
| `for`  | 200M      |       ~0.2 s |      ~15 s  | **~77×**  |
| `strlen`| 20M      |       ~5.3 s |      ~6.0 s | **~1.1×** |
| `chain` | 5M       |       ~4.4 s |      ~4.2 s | **~1.0×** |
| `cast`  | 50M      |       ~0.6 s |      ~8.0 s | **~14×**  |
| `concat`| 5M       |       ~2.2 s |      ~2.2 s | **~1.0×** |
| `field` | 50M      |       ~7.2 s |      ~8.4 s | **~1.2×** |
| `index` | 50M      |       ~7.8 s |      ~7.8 s | **~1.0×** |
| `closure`| 2M      |       ~0.1 s |      ~0.1 s | **~1.0×** |
| `slice` | 5M       |       ~1.8 s |      ~1.9 s | **~1.1×** |
| `dyncall`| 20M     |       ~1.9 s |      ~4.0 s | **~2.2×** |
| `forc`  | 20M      |       ~1.6 s |      ~1.5 s | **~1.0×** |

There are no figures here for `setfield`, `strlit` and `byteslit`; `bench.sh`
times them with the rest.

### Reading the table

`loop` compiles fully to native code: the dispatch loop, the register moves and
the boxed integers all disappear. `mod` gains less because integer `%` is
expensive in itself (a native `srem` plus the guards for zero and overflow that
give the interpreter's errors).

`fib` is bound by calls. The JIT compiles a function together with the functions
it calls, so a call between them is a plain native call: arguments and result in
registers, no VM re-entry, and a recursion-depth check. A call to a function the
JIT can't compile goes through the VM.

`strlen`, `chain`, `concat`, `field`, `index`, `slice`, `closure` and `forc` are
loops of almost nothing but work the VM does for the compiled code, and barely
move. Compiling them pays where that work sits beside native arithmetic, as in
`dyncall`: the counter, the accumulator and the branch are native, and only the
call itself enters the VM.

## What compiles

**Numbers and control flow** are native: integers of every width, `f32`, `f64`
and `bool`; arithmetic, bitwise operators, shifts and comparisons; branches and
loops, with a `for` over an integer range folded into a counter; `to_float`,
`to_int`, `sqrt`, `floor`, `ceil`, `round` and `abs`. Float `%` and `round` call
a helper. An integer-to-integer `as` is a range check that raises the
interpreter's error; an `as` from a float is left to the interpreter.

An `f32` that reaches compiled code working in `f64` (an item of an untyped list,
say) is taken as an `f64`, which holds every `f32` exactly. An integer of another
width than the code was compiled for raises a type error instead.

**Heap values** (strings, lists, maps, structs, enums, closures) are opaque to
compiled code, which holds pointers to them and asks the VM for each operation:
method calls, operators, field and index reads and assignments, slices,
literals, construction, pattern matching and `?`. A result that is a number or a
`bool` is native from there on. A heap result is owned by the compiled function
and dropped when it returns or raises. A struct parameter that the function
changes is copied first, as structs are values.

**Closures**: a literal is built with its captures by the VM. A body compiles on
its own once it is hot, for the types its inputs have then.

**Generic functions** compile with each value of a type parameter held as an
opaque heap value.

A function that uses anything else is interpreted as a whole. The repository's
README lists every reason, and `xur debug jit <file>` prints the one for each
function of a file.

## The adaptive JIT

A function with no `#[jit]` attribute is compiled once it is hot: after 100
calls, or when its loops have gone round often enough, in which case the next
call runs the compiled code. `#[jit(always)]` compiles at the first call and
`#[jit(never)]` opts out. `XUR_JIT=off` turns the detection off and leaves
`#[jit(always)]` working, which is why `bench.sh` sets it.

The detection costs code that stays interpreted next to nothing: a loop of 40M
calls to a function that can't be compiled took 17.35 s with it and 17.39 s
without.
