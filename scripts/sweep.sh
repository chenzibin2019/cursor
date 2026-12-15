#!/usr/bin/env bash
# Runs `cursor gen` and `cursor synth --stats` for every scenario on a list of topologies and
# prints one table row per run.
#
# Usage: scripts/sweep.sh [TOPOLOGY ...]
#   default topologies: abilene ring:12 grid:5x5 ba:50:2 ba:100:3
#   SEED (environment, default 0) is passed to `cursor gen --seed`.
#
# Columns: topology, scenario, routers, updates, rules, levels, exit code of synth, synthesis
# wall time in seconds (the engine call only). Exit codes of synth: 0 an order, 1 a failure (a
# budget, for instance), 3 an unsafe end configuration, 5 no safe order exists (cyclic stringent
# rules and the exact search proved that no order satisfies the rules). A generator failure
# shows as `gen:<code>` in the exit column. The summary line has more fields (what the fallback
# did); this table reads the first seven. Instances and outputs live in a temporary directory
# that is removed on exit.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
seed="${SEED:-0}"
scenarios=(fm2scrr scrr2fm fm2mcrr mcrr2fm fm2msrr double-igp halve-igp acquisition split)
if [ "$#" -gt 0 ]; then
    topologies=("$@")
else
    topologies=(abilene ring:12 grid:5x5 ba:50:2 ba:100:3)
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
    echo "sweep.sh: binary not found at $cursor" >&2
    exit 1
fi

tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

fmt='%-14s %-12s %8s %8s %8s %7s %5s %10s\n'
# shellcheck disable=SC2059
printf "$fmt" topology scenario routers updates rules levels exit synth_s
for topo in "${topologies[@]}"; do
    for sc in "${scenarios[@]}"; do
        instance="$tmp/instance.json"
        code=0
        "$cursor" gen "$sc" --topology "$topo" --seed "$seed" -o "$instance" \
            2>"$tmp/gen.err" || code=$?
        if [ "$code" -ne 0 ]; then
            # shellcheck disable=SC2059
            printf "$fmt" "$topo" "$sc" - - - - "gen:$code" -
            sed 's/^/    /' "$tmp/gen.err" >&2
            continue
        fi
        code=0
        "$cursor" synth "$instance" --stats --summary -o "$tmp/out.json" 2>"$tmp/synth.err" \
            || code=$?
        line="$(grep '^summary' "$tmp/synth.err" || true)"
        if [ -z "$line" ]; then
            # Usage errors (exit 2) stop before the summary is printed.
            line="summary	-	-	-	-	$code	-"
        fi
        IFS=$'\t' read -r _ routers updates rules levels exit_code secs _ <<<"$line"
        # shellcheck disable=SC2059
        printf "$fmt" "$topo" "$sc" "$routers" "$updates" "$rules" "$levels" "$exit_code" "$secs"
    done
done
