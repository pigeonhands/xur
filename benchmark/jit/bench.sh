#!/usr/bin/env bash
# Times the same i64 loop as native JIT code vs interpreted. Needs a jit build:
#   (cd ../.. && cargo build --release -p xur --features jit)
set -euo pipefail
cd "$(dirname "$0")"
XUR=../../target/release/xur
# Measure explicit `#[jit(...)]` vs the interpreter: turn OFF adaptive auto-JIT
# so the `_interp` baselines (e.g. recursive `fib`) stay interpreted instead of
# compiling themselves once hot. `#[jit(always)]` still compiles regardless.
export XUR_JIT=off
TIMEFORMAT='%3U user  %3R real'
for case in loop_jit loop_interp mod_jit mod_interp fib_jit fib_interp float_jit float_interp float_call_jit float_call_interp conv_jit conv_interp fmod_jit fmod_interp for_jit for_interp strlen_jit strlen_interp chain_jit chain_interp cast_jit cast_interp concat_jit concat_interp field_jit field_interp index_jit index_interp closure_jit closure_interp slice_jit slice_interp dyncall_jit dyncall_interp forc_jit forc_interp setfield_jit setfield_interp pointer_jit pointer_interp strlit_jit strlit_interp byteslit_jit byteslit_interp; do
    echo "=== $case ==="
    { time "$XUR" run "$case.xur"; } 2>&1
done
