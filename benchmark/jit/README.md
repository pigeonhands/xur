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
- `cast_{jit,interp}.xur` — a loop doing an integer `as` cast each iteration
  (`(i % 256) as u8`, then `as i64`): the cast compiles to a checked native
  conversion rather than forcing a fallback.
- `concat_{jit,interp}.xur` — a loop concatenating strings with `+` (a heap
  operator dispatched to the VM): allocation-bound, so coverage not speed.
- `field_{jit,interp}.xur` — a loop reading numeric struct fields (each a
  `Field` dispatched to the VM) and summing them with native arithmetic:
  measures whether the surrounding native work offsets the per-read FFI cost.
- `index_{jit,interp}.xur` — the same shape but reading list elements by index
  (each an `Index` dispatched to the VM, operands marshalled as trampoline
  cells).
- `setfield_{jit,interp}.xur` — a loop assigning two fields of a local struct
  (each a `SetField` dispatched to the VM, which writes the field in place).
- `strlit_{jit,interp}.xur` — a loop evaluating a string literal each
  iteration (the value shares the literal's text).
- `byteslit_{jit,interp}.xur` — a loop evaluating a 64-byte `b"..."` literal
  each iteration (a new buffer each time, copied from the literal's bytes).

Both halves of each pair print the same result; only the time differs.

`bench.sh` sets `XUR_JIT=off`, which turns off only the adaptive JIT: the
`_interp` scripts stay interpreted and the `_jit` ones, marked
`#[jit(always)]`, still compile. A `xur` built without `--features jit` has
no JIT at all and runs both halves of a pair at the same speed.

The code is generated at Cranelift's `speed` optimisation level. Against its
unoptimised level that is about 3x on `mod`, 4.7x on `cast` and 25% on `loop`
and `for` (best of five runs each, on a machine busy with other work); the
cases bound by calls into the VM do not move.

## Result (this machine, release built with thin LTO)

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

(The multipliers dropped a little from earlier because enabling LTO made the
*interpreter* baseline faster; the native JIT times are unchanged.)

`strlen` and `chain` are the method-bound extreme and barely move (`chain` even
breaks even): each string method is a VM round-trip, and `chain`'s owned heap
results add a `Value` clone/drop per step. They're here to show the JIT now
*compiles* such code rather than bailing — the gain is everywhere these calls
sit next to native work, not in a loop that is nothing but calls.

The `loop` case compiles fully to native code: the dispatch loop, register
moves, and i64 arithmetic all disappear. `mod` wins less because integer `%`
is intrinsically expensive (a native `srem` plus the zero/overflow guards that
reproduce the interpreter's semantics), but it is still a large win.

`fib` is call-bound, and it is now fast because calls between compiled
functions are **direct native calls**: the JIT compiles the whole group of
mutually-reachable compilable functions together, so a call is a plain
Cranelift `call` to the callee — arguments in registers, result in a register,
no VM re-entry. The only per-call overhead left is a cheap recursion-depth
guard. A call *out* of the compiled group (to a function the JIT can't handle)
still falls back to the runtime trampoline.

The JIT now compiles integer arithmetic (`+ - * / %`), bitwise ops, shifts,
comparisons, control flow, direct calls to statically-known functions (self-
and mutual recursion included), and `f64` arithmetic/comparisons (an i64 and an
f64 register may coexist in one function). `f64` values now cross calls — both
as arguments and as results, through direct native calls and the trampoline —
so a float-using function may call and be called. The numeric-conversion and
float intrinsic methods also compile: `i64::to_float`, `f64::to_int` (the
int↔float casts, matching Rust's `as`), and `f64`'s `sqrt`/`floor`/`ceil`/
`round`/`abs` (`round` via a helper, to match the interpreter's half-away-from-
zero rounding), and float `%` (a helper, since Cranelift has no `frem`). An
integer-range `for` loop (`for i in a..b` / `a..=b`) compiles too: the range
iterator is folded into a native i64 counter rather than a heap iterator, so
there is no per-step `Next`/boxing (`break`/`continue` work, being plain jumps).
Narrower integer types (`i8`..`u64`, `usize`/`isize`), `f32`, and `bool` all
compile (each boxed/unboxed at its own type at the VM boundary). The **int→int
`as` cast** compiles too, which is what makes narrow integers actually usable:
an integer literal is `i64`, so almost any narrow-int expression (`i + 1`, an
explicit cast) needs an `as`, and previously any width-changing `as` forced the
whole function to interpret. In xur `as` is a *checked* assertion rather than
C-style truncation, so the compiled cast range-checks the value and reproduces
the interpreter's exact `` expected `T`, found N `` raise when it doesn't fit
(the check runs in `i128` so it is exact even at the `u64`/`i64` boundary). As
`cast` shows (~14×), a narrow-int loop is now fully native. Int↔float `as`
(which xur raises on — it is not a numeric converter) still falls back to the
interpreter. An integer literal takes the type a binding declares for it
(`let x: u8 = 5`), so a loop over such a variable is native too.

**Method calls on heap receivers** (strings, lists, structs — `s.len()`,
`s.contains(t)`, …) and non-inlined numeric methods (`n.min(m)`, `n.pow(k)`)
now compile too: the receiver and any heap arguments are borrowed from the live
frame and the call dispatches through the VM's method dispatch, while the
surrounding control flow and the native (int/float/bool) result stay compiled.
The result register's type is inferred from how it is used. As `strlen` shows,
a loop that is *mostly* method calls wins only slightly (each call is a VM
round-trip); the value is coverage — a function stops falling back wholesale —
plus keeping interspersed native work native.

Heap *results* compile too, so **method chains** (`s.to_upper().trim().len()`),
string literals (`s.contains("x")`), and heap temporaries in loops stay
compiled. An owned heap result lives in a native spill area of `Value` slots and
is dropped automatically on every exit (including a raise); the JIT only moves
pointers, with every `Value` clone/drop done by a VM helper (so it's memory-safe
under AddressSanitizer). A heap `Copy` (a `let` binding) clones, so each owned
value is independent.

**Heap returns** compile as well: a function returning a `str`/list (`fn
shout(s: str) -> str { s.to_upper() }`) is compiled, so a `-> str` signature no
longer forces the whole body to interpret. The two-entry ABI can't move an owned
`Value` out through its native result register, so the compiled code clones the
returned value straight into the VM's result slot (reusing the slot the wrapper
already passes in) and still drops every owned heap temporary on the way out.
This is pure coverage, not speed — a returning function is one more VM-boxed
`Value` either way — but it keeps any native work in such a function compiled
rather than bailing wholesale.

**Heap operators** compile as well: a `Binary` with heap operands — string/list
`+` concatenation, or a heap comparison (`==`, `<`, …) — is dispatched to the
VM's operator (which also raises the exact error for an unsupported combo like
`str - str`). A concatenation produces an owned heap result (kept in the spill
area and dropped like a heap method result); a comparison produces a native
bool. This also fixed a latent bug: a heap comparison used as a *branch
condition* (`if s1 == s2`) previously compiled to a native integer compare of
the operand register pointers — comparing identities, not contents — and now
dispatches correctly. As `concat` shows (~1.0×) it is allocation-bound, so the
value is coverage plus that correctness fix.

**Field reads** compile too: `base.field` on a heap value (a struct, tuple, …)
is a `Field` instruction dispatched to the VM's field accessor. A numeric field
is a native result that feeds straight into native arithmetic; a string/struct
field is an owned heap result (kept in the spill area, dropped like a heap
method result) that can chain into a method. Each read still crosses the FFI
boundary, so `field` is a coverage win — it keeps functions that touch struct
fields compiled instead of bailing wholesale, rather than speeding the read
itself. **Index reads** compile the same way: `base[index]` on a heap collection is an
`Index` instruction whose two operands are marshalled as trampoline cells (like
a method call's arguments) and dispatched to the VM's indexing operator, which
rebuilds them — so an integer element or a map key works without special-casing
the index type. A scalar element is a native result; a heap element (a nested
collection, a string) is an owned heap result. Like `field` it is a coverage
win (the read itself still crosses the FFI boundary). An index *assignment* `base[index] = value` compiles too (a `SetIndex`
dispatched to the VM; the collection mutates through its shared `Arc`, so no
result crosses back). **Collection literals** — a list `[..]`, a tuple, a map
`#{..}` — also compile: the element registers are marshalled as trampoline
cells and the VM builds the owned heap value into the spill area. A field *assignment* `base.field = value` compiles too (a `SetField` via the
VM's setter, which returns the updated struct; the result lands in the dst's
slot). Because structs are by-value, a mutated struct *parameter* is promoted to
a slot that is clone-initialised from the incoming value at entry, so the
function mutates its own copy and the caller's struct is untouched.

A **range-slice** index such as `s[1..3]` compiles: a range used as a value (not
the folded `Range` of a `for` loop) builds a `Value::range` from its native i64
bounds into the spill area, and the existing index path slices it. Open-ended
(`xs[2..]`, `xs[..2]`), inclusive (`xs[1..=3]`) and dynamic bounds all work, and
an out-of-range slice raises exactly as the interpreter does. It is
allocation-bound (`slice` ~1.1×).

**`bytes` literals** compile too: each evaluation of a `b"..."` literal has the
VM copy the literal's bytes, where the program holds them, into a new `bytes`
value (so changing one never changes the literal). A string literal's value
shares the text the program holds, as when interpreted.

**Closures** compile as well. A `|..| ..` literal is built natively: its
captures are marshalled as trampoline cells and the VM constructs an owned
`closure` value, resolving the body from the compiled function's own
`closures[idx]` (the JIT only compiles non-generic functions, so the closure's
type arguments are always empty). The body itself runs interpreted when the
closure is later invoked — e.g. inside a method it is passed to — so a
closure-bound benchmark like `closure` is ~1.0×; the win is that a hot function
which *builds* a closure (a common `xs.filter(|x| ..)` shape) no longer bails
wholesale.

A **dynamic call** — one whose callee is a value (a function passed as a
parameter, or a local closure called directly, as opposed to `f(x)` naming a
known function) — compiles too: the callee and arguments are marshalled as
trampoline cells and the VM's `call_value` dispatches, with the result and any
raised error handled exactly as for a method call. Unlike the construction
operations above, this one shows a real speedup when it sits in a hot loop
(`dyncall` ~2.2×): the loop's counter, accumulator and branch run native while
only the call itself crosses into the VM, so the per-iteration bytecode-dispatch
cost the interpreter pays is gone. With this, both building and *calling*
function values stay compiled.

A **`for` loop over a collection** — `for x in xs`, as opposed to the integer
range `for i in a..b` that folds into a native counter — compiles too: the
iterator is built once into the spill area and each `Next` advances it, binding
the item natively (iterating `[i64]`/`bytes`) or into an owned slot (iterating
`[str]` or a `str`'s characters). Nested loops hold several iterators at once,
and iterating a non-iterable raises as the interpreter does. The per-item
advance goes through the VM's boxed iterator (a `dyn` iterator behind a mutex,
boxing each element), which is the same cost both ways — so a loop with a
trivial body is iterator-bound (`forc` ~1.0×); the compile win shows up when the
loop *body* carries real native work.

**Pattern matching and ADTs** compile too — the last big "whole function bails"
trigger for an ADT-first language. A `match`, a destructuring `let`, an `if let`
and the arms the compiler lowers them to all compile: the predicates
(`IsCtor`/`IsTuple`/`IsList`/`IsRecord`/`RecordArity`) test a borrowed value and
produce a native bool, positional projection (`Project`, a destructuring bind)
reads an element as a native or owned-heap result, and the `NoMatch`/
`Unreachable` tails raise the interpreter's exact message. **Construction**
compiles the other direction: an ADT value `ctor(fields…)` (`Adt` — xur's own
structs and enums), an anonymous record `@{…}` (`RecordLit`), and a native-typed
record of a reflected Rust type (`Record`, both named-field and tuple-variant
shapes) build their owned value into the spill area from marshalled field cells.
A field value is typed from the constructor's declared field type, so a field
computed from a projected value (`Code(n + 1)`) still infers natively. Finally
the **`?` operator** compiles: `value?` is a pattern match (`IsTryUnwrap`,
binding the unwrapped payload native or heap) plus an early return (`TryReturn`)
that records the `?` source span, so an error propagated out of compiled code
carries the same trace as one from the interpreter. These are coverage wins
(each crosses the FFI boundary), but together they let an everyday
`match`/destructure/`?` function stay compiled instead of bailing wholesale.

## Adaptive auto-JIT

A function with no `#[jit]` attribute is now **auto-compiled once it gets hot**
(called past a threshold, or its loops going round often enough, which
the next call then gains from), so hot code speeds up without annotating every
function; `#[jit(always)]` still forces compilation up front, `#[jit(never)]`
opts out. This only happens in a `jit`-enabled build, and `XUR_JIT=off` turns
the auto-detection off entirely (explicit `#[jit]` is unaffected) — which this
script sets, so the measurements above stay a clean explicit-JIT-vs-interpreter
comparison.

The detection is free for code that stays interpreted: a 40M-call loop over a
non-compilable function measured ~17.35 s with it on vs ~17.39 s with
`XUR_JIT=off` (within noise; the per-call decision sits behind a one-entry
cache). A hot *compilable* function instead auto-compiles and runs native.
