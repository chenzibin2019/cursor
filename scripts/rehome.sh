#!/usr/bin/env bash
# Prints the table of `fm2mcrr-rehome` in the README: the full iBGP mesh becomes route-reflector
# clusters while the eBGP session of every egress router moves to a router of its cluster, on
# `ba:<n>:3` for the sizes of the scaling table; reachability of every prefix from every router.
# For reference, the same instance without the eBGP moves (`fm2mcrr`, same seed) as well.
#
# Usage: scripts/rehome.sh [ROUTERS ...]
#   default sizes: 100 142 200 320 450 640 775 1000
#   REPS (environment, default 5): runs per cell; the smallest time is printed.
#   SEED (environment, default 0) is passed to `cursor gen --seed`.
#
# Columns: routers; updates of fm2mcrr-rehome and how many of them are eBGP changes; then for
# fm2mcrr-rehome the number of rules, the number of levels, the synthesis time (the engine call
# only, from `--summary`) and the time of the whole `cursor synth` process (reading the instance
# and writing the order included), both in seconds; then the engine time and the rules of fm2mcrr.
# A cell whose run does not exit with 0 shows `exit:<code>`.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
seed="${SEED:-0}"
reps="${REPS:-5}"
if [ "$#" -gt 0 ]; then
    sizes=("$@")
else
    sizes=(100 142 200 320 450 640 775 1000)
fi

(cd "$root" && cargo build --release --quiet -p cursor-cli)
target_dir="${CARGO_TARGET_DIR:-target}"
case "$target_dir" in
    /*) ;;
    *) target_dir="$root/$target_dir" ;;
esac
cursor="$target_dir/release/cursor"
if [ ! -x "$cursor" ]; then
    echo "rehome.sh: binary not found at $cursor" >&2
    exit 1
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# run SCENARIO N: sets `updates`, `rules`, `levels`, `secs` and `whole` (best of $reps each).
run() {
    local scenario="$1" n="$2" code line s t0 t1 w
    updates=-
    rules=-
    levels=-
    secs=
    whole=
    "$cursor" gen "$scenario" --topology "ba:$n:3" --seed "$seed" -o "$tmp/instance.json" \
        2>"$tmp/gen.err" || {
        secs="gen:$?"
        whole="$secs"
        sed 's/^/    /' "$tmp/gen.err" >&2
        return
    }
    for _ in $(seq "$reps"); do
        code=0
        t0=$(date +%s%N)
        "$cursor" synth "$tmp/instance.json" --summary -o "$tmp/out.json" 2>"$tmp/synth.err" ||
            code=$?
        t1=$(date +%s%N)
        line="$(grep '^summary' "$tmp/synth.err" || true)"
        if [ -n "$line" ]; then
            IFS=$'\t' read -r _ _ updates rules levels _ s _ <<<"$line"
        fi
        if [ "$code" -ne 0 ] || [ -z "$line" ]; then
            secs="exit:$code"
            whole="$secs"
            return
        fi
        w=$(awk -v a="$t0" -v b="$t1" 'BEGIN { printf "%.6f", (b - a) / 1e9 }')
        if [ -z "$secs" ] || awk -v a="$s" -v b="$secs" 'BEGIN { exit !(a < b) }'; then
            secs="$s"
        fi
        if [ -z "$whole" ] || awk -v a="$w" -v b="$whole" 'BEGIN { exit !(a < b) }'; then
            whole="$w"
        fi
    done
}

fmt='%8s %9s %5s  %8s %6s %10s %10s  %10s %8s\n'
# shellcheck disable=SC2059
printf "$fmt" routers updates ebgp rules levels engine_s whole_s fm2mcrr_s rules
for n in "${sizes[@]}"; do
    run fm2mcrr-rehome "$n"
    ebgp=$(grep -o '"id":"\(up\|down\)-' "$tmp/instance.json" | wc -l | tr -d ' ')
    row=("$n" "$updates" "$ebgp" "$rules" "$levels" "$secs" "$whole")
    run fm2mcrr "$n"
    row+=("$secs" "$rules")
    # shellcheck disable=SC2059
    printf "$fmt" "${row[@]}"
done
