#!/usr/bin/env bash
# Prints the scaling table of the README: `fm2msrr` on `ba:<n>:3` for a list of sizes, under
# three sets of properties: reachability; reachability and waypoint (`--primary-prefix`); waypoint
# only, read by egress (`--primary-prefix --waypoints-only`, `synth --egress-waypoints`).
#
# Usage: scripts/scale.sh [ROUTERS ...]
#   default sizes: 100 142 200 320 450 640 775 1000
#   REPS (environment, default 5): runs per cell; the smallest time is printed.
#   SEED (environment, default 0) is passed to `cursor gen --seed`.
#
# Columns: routers, updates, then for each set of properties the synthesis wall time in seconds
# (the engine call only) and the number of rules. A cell whose run does not exit with 0 shows
# `exit:<code>` (`exit:5`: no safe order exists; `exit:1`: a failure such as a budget).
# Instances and outputs live in a temporary directory that is removed on exit.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
seed="${SEED:-0}"
reps="${REPS:-5}"
if [ "$#" -gt 0 ]; then
    sizes=("$@")
else
    sizes=(100 142 200 320 450 640 775 1000)
fi

# Build once, then call the binary directly so that cargo's own time is not measured.
(cd "$root" && cargo build --release --quiet -p cursor-cli)
target_dir="${CARGO_TARGET_DIR:-target}"
case "$target_dir" in
    /*) ;;
    *) target_dir="$root/$target_dir" ;;
esac
cursor="$target_dir/release/cursor"
if [ ! -x "$cursor" ]; then
    echo "scale.sh: binary not found at $cursor" >&2
    exit 1
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# cell N GEN_FLAGS -- SYNTH_FLAGS: sets `updates`, `secs` (best of $reps) and `rules`.
cell() {
    local n="$1" code line s
    shift
    local gen_flags=()
    while [ "$1" != "--" ]; do
        gen_flags+=("$1")
        shift
    done
    shift
    updates=-
    rules=-
    secs=
    code=0
    # (the `+` form keeps an empty array from tripping `set -u` in older bash versions)
    "$cursor" gen fm2msrr --topology "ba:$n:3" --seed "$seed" \
        ${gen_flags[@]+"${gen_flags[@]}"} -o "$tmp/instance.json" 2>"$tmp/gen.err" || code=$?
    if [ "$code" -ne 0 ]; then
        secs="gen:$code"
        sed 's/^/    /' "$tmp/gen.err" >&2
        return
    fi
    for _ in $(seq "$reps"); do
        code=0
        "$cursor" synth "$tmp/instance.json" --summary -o "$tmp/out.json" "$@" \
            2>"$tmp/synth.err" || code=$?
        line="$(grep '^summary' "$tmp/synth.err" || true)"
        if [ -n "$line" ]; then
            IFS=$'\t' read -r _ _ updates rules _ _ s _ <<<"$line"
        fi
        if [ "$code" -ne 0 ] || [ -z "$line" ]; then
            secs="exit:$code"
            return
        fi
        if [ -z "$secs" ] || awk -v a="$s" -v b="$secs" 'BEGIN { exit !(a < b) }'; then
            secs="$s"
        fi
    done
}

fmt='%8s %9s  %10s %8s  %10s %8s  %10s %8s\n'
# shellcheck disable=SC2059
printf "$fmt" routers updates reach_s rules both_s rules waypoint_s rules
for n in "${sizes[@]}"; do
    cell "$n" --
    row=("$n" "$updates" "$secs" "$rules")
    cell "$n" --primary-prefix --
    row+=("$secs" "$rules")
    cell "$n" --primary-prefix --waypoints-only -- --egress-waypoints
    row+=("$secs" "$rules")
    # shellcheck disable=SC2059
    printf "$fmt" "${row[@]}"
done
