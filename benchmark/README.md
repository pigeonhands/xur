# xur vs Python benchmark

A harness comparing the release `xur` interpreter against
CPython on equivalent compute tasks, with timestamped results (kept
out of git) for spotting regressions over time.

## Run

```sh
(cd .. && cargo build --release -p xur)   # the harness uses ../target/release/xur
./run.sh                                   # best-of-5
RUNS=10 ./run.sh                           # more repetitions (fastest wins)
```

Each case (`cases/<name>.xur` + `cases/<name>.py`) is a byte-for-byte equivalent
computation. `run.sh` checks that xur and Python print the same answer before
timing, so a divergence (e.g. an i64 overflow) is caught, not silently timed.

Timing is **user+sys CPU time** (best of N after a warmup), not wall-clock: these
tasks are single-threaded and CPU-bound, so CPU time drops the scheduler/machine-load
noise (~±2% vs ±15% wall) that otherwise drowns out the small regressions this is
meant to catch. When the whole machine is busy, xur and Python inflate together, so
the **`xur/py` ratio** is the stable signal — watch it, not the raw ms.

## Cases

| case | what it stresses |
|------|------------------|
| `fib`    | recursive Fibonacci — function-call overhead |
| `loop`   | a 5M-iteration modular arithmetic loop — loop + integer ops |
| `forrange` | a `for` over a range of 5M integers |
| `nested` | two nested `for` loops over ranges, 2000 × 2000 rounds |
| `fields` | 5M struct field reads + writes — named-field get/set on a `Value::Adt` |
| `calls` | 2M iterations × 3 calls to small functions (typed integer parameters, a struct argument), alternating callees — the fixed cost of a call |
| `methods` | 2M iterations × 3 `receiver.method()` calls (two `impl` methods on a struct, one built-in list method) — runtime method dispatch |
| `float` | 3M iterations of an `f64` multiply and add |
| `index` | 3M iterations reading one list element and writing another — indexing and the element-type check |
| `closure` | 2M calls of a closure that reads a captured variable |
| `strs` | 1M iterations joining two short strings, comparing the result and taking its length |
| `push` | a list built by 2M `push` calls, then a `for` loop over it |
| `enums` | 1M iterations × 3 calls that `match` on an enum, two of them on a newly built value |
| `localstruct` | a struct in a variable with no written type, in a function called 60k times |
| `structlist` | a list of structs read by item and by index, in a function called 60k times |
| `structwrite` | 1M rounds changing a field of a struct in a list |

`loop` is kept modular so the running sum stays within i64, matching Python
(whose ints are arbitrary-precision) — this measures interpreter speed, not
numeric semantics.

## Results

Every run writes:

- `results/<timestamp>.json` — the full run (timestamp, git commit, host, per-case ms + ratio).
- `results/history.csv` — one row per case per run: `timestamp,commit,case,xur_ms,python_ms,ratio`.

**Regression check:** the `xur/py` ratio (and `xur_ms`) should be stable or fall
across commits. A rise versus earlier `history.csv` rows at the same case is a
regression — bisect the commits between the two timestamps.

```sh
column -t -s, results/history.csv     # read the trend
```

## Flamegraphs

`./flamegraph.sh` profiles the interpreter on each case with the in-process
`pprof` sampler (no `perf`, no root) and writes `results/flame-<case>-<ts>.svg`:

```sh
./flamegraph.sh          # fib + loop
./flamegraph.sh loop     # just one case
```

It builds xur with the `profiling` cargo profile (release + debug info) and the
`profiling` feature, then runs each case with `XUR_PROFILE` set so pprof writes
the SVG. Open the `.svg` in a browser; width is self-time, so the widest frames
are where to optimize. Profile `loop` first — its shallow stack gives the
cleanest graph; deep recursion (`fib`) is noisier.

The same capability is built into xur directly: any
`XUR_PROFILE=out.svg xur run script.xur` (built with `--features profiling`)
writes a flamegraph for that run.

## Adding a case

Drop `cases/<name>.xur` and `cases/<name>.py` computing the same thing (same
printed output), then add `<name>` to the `cases=(...)` list in `run.sh`
and to the profiling loop in `pgo-build.sh`.
