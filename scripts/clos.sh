#!/usr/bin/env bash
# Prints the table of the Clos refresh (`clos-refresh`) for a list of fabric sizes: the default
# refresh (one spine replaced in each of planes 0 and 1, a fabric switch in every fourth pod),
# then the same with two spines replaced per plane (`--spine-swaps 2`).
#
# Usage: scripts/clos.sh [PODS ...]
#   default sizes: 8 16 32 48 64 96 128 192 256
#   REPS (environment, default 3): runs per cell; the smallest time is printed.
#   LIMIT (environment, default 600): seconds after which a run is stopped (`timeout`).
#   SWAPS2_MAX (environment, default 128): largest number of pods for the second column.
#   SEARCH (environment, default solver): the fallback's search (`synth --fallback-search`). The
#   README's tables were measured with the solver search, the default then; `cursor synth` now
#   runs the learn search by default (SEARCH=learn).
#
# Columns: pods, routers, updates of the default refresh, rack pairs (property instances), then
# for each refresh the number of rules, the engine time in seconds (`synth --summary`), and the
# step of the exact search that settled the order (`greedy`, `learn` or `solver`; `solver` also
# when the learn search handed the component over). A cell whose run does not exit with 0 shows
# `exit:<code>`.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
reps="${REPS:-3}"
limit="${LIMIT:-600}"
swaps2_max="${SWAPS2_MAX:-128}"
search="${SEARCH:-solver}"
if [ "$#" -gt 0 ]; then
    sizes=("$@")
else
    sizes=(8 16 32 48 64 96 128 192 256)
fi

(cd "$root" && cargo build --release --quiet -p cursor-cli)
target_dir="${CARGO_TARGET_DIR:-target}"
case "$target_dir" in
    /*) ;;
    *) target_dir="$root/$target_dir" ;;
esac
cursor="$target_dir/release/cursor"

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# cell PODS GEN_FLAGS...: sets routers, updates, props, rules, secs (best of $reps), step.
cell() {
    local pods="$1" code line s
    shift
    routers=- updates=- props=- rules=- secs= step=-
    "$cursor" gen clos-refresh --topology "clos:$pods" "$@" -o "$tmp/instance.json" \
        2>"$tmp/gen.err" || {
        secs="gen:$?"
        return
    }
    props="$(sed -n 's/.* \([0-9]*\) property entries.*/\1/p' "$tmp/gen.err")"
    for _ in $(seq "$reps"); do
        code=0
        timeout "$limit" "$cursor" synth "$tmp/instance.json" --summary \
            --fallback-search "$search" -o "$tmp/out.json" 2>"$tmp/synth.err" || code=$?
        line="$(grep '^summary' "$tmp/synth.err" || true)"
        if [ -n "$line" ]; then
            IFS=$'\t' read -r _ routers updates rules _ _ s step _ <<<"$line"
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

fmt='%6s %8s %8s %10s  %9s %10s %7s  %8s %9s %10s %7s\n'
# shellcheck disable=SC2059
printf "$fmt" pods routers updates rack_pairs rules engine_s step updates2 rules2 engine2_s step2
for n in "${sizes[@]}"; do
    cell "$n"
    row=("$n" "$routers" "$updates" "$props" "$rules" "$secs" "$step")
    if [ "$n" -le "$swaps2_max" ]; then
        cell "$n" --spine-swaps 2
        row+=("$updates" "$rules" "$secs" "$step")
    else
        row+=(- - - -)
    fi
    # shellcheck disable=SC2059
    printf "$fmt" "${row[@]}"
done
