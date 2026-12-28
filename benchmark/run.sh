#!/usr/bin/env bash
# Benchmark xur against Python on equivalent compute tasks, saving timestamped
# results so regressions show up over time.
#
#   ./run.sh            # all cases, best-of-5
#   RUNS=10 ./run.sh    # more repetitions (fastest run wins)
#
# Output:
#   results/<timestamp>.json  — full run (timestamp, commit, host, per case)
#   results/history.csv       — one row per case per run, for trend checks
#
# Needs a release xur:  (cd .. && cargo build --release -p xur)
set -euo pipefail
cd "$(dirname "$0")"

XUR="../target/release/xur"
RUNS="${RUNS:-5}"
mkdir -p results

if [[ ! -x "$XUR" ]]; then
    echo "error: $XUR not found — build it: (cd .. && cargo build --release -p xur)" >&2
    exit 1
fi
PY="$(command -v python3 || command -v python || true)"
[[ -n "$PY" ]] || { echo "error: python3 not found" >&2; exit 1; }

stamp="$(date -u +%Y-%m-%dT%H-%M-%SZ)"
commit="$(git -C .. rev-parse --short HEAD 2>/dev/null || echo unknown)"
host="$(uname -sm)"

# min_seconds CMD... -> fastest user+sys CPU seconds over $RUNS runs, after a warmup.
#
# CPU time (not wall-clock) on purpose: these tasks are single-threaded and
# CPU-bound, and CPU time excludes scheduler preemption and machine load, so it
# is far more stable run-to-run (~±2% vs ±15% wall) — which is what makes the
# saved history usable for catching small regressions.
min_seconds() {
    "$@" >/dev/null 2>&1 || true   # warmup (page caches, JIT of the interpreter, etc.)
    local best="" u s t tf
    tf="$(mktemp)"
    for _ in $(seq "$RUNS"); do
        { TIMEFORMAT='%U %S'; time "$@" >/dev/null 2>&1; } 2>"$tf"
        read -r u s <"$tf"
        t=$(awk -v u="$u" -v s="$s" 'BEGIN{print u+s}')
        if [[ -z "$best" ]] || awk -v t="$t" -v b="$best" 'BEGIN{exit !(t<b)}'; then best="$t"; fi
    done
    rm -f "$tf"
    echo "$best"
}

cases=(fib loop forrange nested fields methods calls float index closure strs push enums localstruct structlist structwrite)
json="results/$stamp.json"
hist="results/history.csv"
[[ -f "$hist" ]] || echo "timestamp,commit,case,xur_ms,python_ms,ratio" >"$hist"

echo "xur $("$XUR" run cases/fib.xur >/dev/null 2>&1 && echo ok) @ $commit — best CPU-ms of $RUNS runs"
printf '%-8s %12s %12s %9s\n' case 'xur (cpu-ms)' 'python (cpu-ms)' 'xur/py'
printf -- '-%.0s' {1..45}; echo
entries=""
for c in "${cases[@]}"; do
    # Sanity: both implementations must compute the same answer.
    xo="$("$XUR" run "cases/$c.xur" 2>/dev/null || true)"
    po="$("$PY" "cases/$c.py" 2>/dev/null || true)"
    [[ "$xo" == "$po" ]] || echo "  WARNING: $c output differs (xur='$xo' py='$po')" >&2

    xs=$(min_seconds "$XUR" run "cases/$c.xur")
    ps=$(min_seconds "$PY" "cases/$c.py")
    xms=$(awk -v s="$xs" 'BEGIN{printf "%.1f", s*1000}')
    pms=$(awk -v s="$ps" 'BEGIN{printf "%.1f", s*1000}')
    ratio=$(awk -v a="$xs" -v b="$ps" 'BEGIN{printf "%.2f", a/b}')
    printf '%-8s %12s %12s %8sx\n' "$c" "$xms" "$pms" "$ratio"
    echo "$stamp,$commit,$c,$xms,$pms,$ratio" >>"$hist"
    entries="$entries${entries:+,}{\"case\":\"$c\",\"xur_ms\":$xms,\"python_ms\":$pms,\"ratio\":$ratio}"
done

printf '{"timestamp":"%s","commit":"%s","host":"%s","runs":%s,"cases":[%s]}\n' \
    "$stamp" "$commit" "$host" "$RUNS" "$entries" >"$json"

echo
echo "saved $json  (appended to $hist)"
echo "lower xur/py is better; a rise vs earlier rows in $hist is a regression."
