#!/usr/bin/env bash
# Times the same i64 loop as native JIT code vs interpreted. Needs a jit build:
#   (cd ../.. && cargo build --release -p xur --features jit)
set -euo pipefail
cd "$(dirname "$0")"
XUR=../../target/release/xur
TIMEFORMAT='%3U user  %3R real'
for case in loop_jit loop_interp mod_jit mod_interp fib_jit fib_interp float_jit float_interp float_call_jit float_call_interp conv_jit conv_interp fmod_jit fmod_interp for_jit for_interp; do
    echo "=== $case ==="
    { time "$XUR" run "$case.xur"; } 2>&1
done
