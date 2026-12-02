#!/usr/bin/env bash
# Generate CPU flamegraphs of the release-ish xur interpreter on each benchmark
# case, using the in-process pprof sampler (no perf, no root needed).
#
#   ./flamegraph.sh            # all cases
#   ./flamegraph.sh fib        # just one case
#
# Output: results/flame-<case>-<timestamp>.svg  (open in a browser)
#
# Uses the `profiling` cargo profile (release + debug info) and the `profiling`
# feature, so pprof can symbolicate. Normal `--release` builds are untouched.
#
# If the stacks look shallow or garbled (DWARF unwinding inside the signal
# handler), rebuild with frame-pointer unwinding instead:
#   RUSTFLAGS="-C force-frame-pointers=yes" \
#     cargo build --profile profiling --features "profiling pprof/frame-pointer" -p xur
set -euo pipefail
cd "$(dirname "$0")"

XUR="../target/profiling/xur"
mkdir -p results

echo "building xur (profile=profiling, features=profiling) ..."
(cd .. && cargo build --profile profiling --features profiling -p xur)

stamp="$(date -u +%Y-%m-%dT%H-%M-%SZ)"
cases=("$@")
[[ ${#cases[@]} -gt 0 ]] || cases=(fib loop)

for c in "${cases[@]}"; do
    svg="results/flame-$c-$stamp.svg"
    json="results/flame-$c-$stamp.json"
    echo "profiling $c -> $svg + $json"
    XUR_PROFILE="$svg" "$XUR" run "cases/$c.xur" >/dev/null   # visual flamegraph
    XUR_PROFILE="$json" "$XUR" run "cases/$c.xur" >/dev/null  # self-time ranking + folded stacks
    echo "  top self-time:"
    python3 - "$json" <<'PY' 2>/dev/null || true
import json, sys
d = json.load(open(sys.argv[1]))
for r in d["self_time"][:5]:
    print(f"    {r['self_pct']:5.1f}%  {r['func']}")
PY
done

echo
echo "profiles written under $(pwd)/results/ — open the .svg in a browser; read the .json for self-time."
