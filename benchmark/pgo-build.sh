#!/usr/bin/env bash
# Build a profile-guided-optimized (PGO) release `xur`, on top of the thin-LTO
# release profile. PGO is the other half of what makes distro CPython fast
# (`--enable-optimizations` = PGO + LTO); here it roughly halves the gap on
# call-bound code (recursive `fib`: ~4.1x -> ~2.3x vs CPython) while leaving the
# tight-loop and field cases ~unchanged.
#
#   ./pgo-build.sh        # produces an optimized ../target/release/xur
#   ./run.sh              # then benchmark it
#
# How it works (three phases):
#   1. Build an *instrumented* xur (`-Cprofile-generate`).
#   2. Run a representative workload so it records which code is hot — the
#      benchmark cases (heavy compute) plus every standalone example/lang script
#      (broad instruction coverage, so PGO optimises general use, not just fib).
#   3. Merge the profiles and rebuild with `-Cprofile-use`.
#
# Requires the llvm-tools component for `llvm-profdata`:
#   rustup component add llvm-tools-preview
#
# NOTE: the result is NOT reproduced by a plain `cargo build --release` (that
# rebuilds without the profile). Re-run this script to refresh the PGO binary,
# e.g. after interpreter changes or to retune for a different workload.
set -euo pipefail
cd "$(dirname "$0")"

sysroot="$(rustc --print sysroot)"
profdata="$(find "$sysroot" -name llvm-profdata -print -quit 2>/dev/null || true)"
if [[ -z "$profdata" ]]; then
    echo "error: llvm-profdata not found — run: rustup component add llvm-tools-preview" >&2
    exit 1
fi

pgo="$(mktemp -d)"
trap 'rm -rf "$pgo"' EXIT

echo "==> [1/3] building instrumented xur (this is slow; LTO + instrumentation)"
(cd .. && RUSTFLAGS="-Cprofile-generate=$pgo" cargo build --release -p xur)
xur=../target/release/xur

echo "==> [2/3] profiling: benchmark cases (x2) + standalone example/lang scripts"
for _ in 1 2; do
    for c in fib loop fields methods calls float index closure strs push enums; do "$xur" run "cases/$c.xur" >/dev/null; done
done
for f in ../example/lang/*.xur; do
    timeout 30 "$xur" run "$f" >/dev/null 2>&1 || true   # skip any needing args/files
done

echo "==> merging profiles"
"$profdata" merge -o "$pgo/merged.profdata" "$pgo"/*.profraw

echo "==> [3/3] rebuilding with the profile"
(cd .. && RUSTFLAGS="-Cprofile-use=$pgo/merged.profdata -Cllvm-args=-pgo-warn-missing-function" \
    cargo build --release -p xur)

echo
echo "done — ../target/release/xur is now PGO-optimized. Benchmark with ./run.sh."
