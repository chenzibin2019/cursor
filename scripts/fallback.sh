#!/usr/bin/env bash
# Evaluates the fallback on the A-B rules on generated scenarios (README, "The fallback on the
# A-B rules"): how many inputs have cyclic stringent rules, which step settles them, and how
# much of each rule set reaches the solver. The fallback runs its solver search
# (`--fallback-search solver`, the paper's SMT fallback), with which the README's tables were
# measured; the learn search, the default, is measured by eval/eval.py learn and
# eval/fallback_compare.py.
#
# Usage: scripts/fallback.sh igp|bgp
#   igp  double-igp and halve-igp on abilene, ba:50:2 and ba:100:3 with 1, 5, 10, 20 and 50
#        waypoint flows.
#   bgp  the seven BGP scenarios on abilene, ba:100:3, ba:200:3, ba:450:3 and ba:1000:3 with the
#        reachability properties (reach), with --primary-prefix (both) and with --primary-prefix
#        --waypoints-only (waypoint); acquisition and split take no primary prefix and run with
#        the reachability properties only.
# Environment:
#   SCENARIOS  scenario names that replace the group's list, separated by spaces
#   TOPOLOGIES topology specs that replace the list above, separated by spaces
#   SEEDS      seeds per cell, counted from 0 (default 20)
#   BIG_SEEDS  the same for ba:450:3 and ba:1000:3 (default 5)
#   LIMIT      seconds one `cursor synth` run may take (default 60); a longer run is stopped
#   JOBS       runs at a time (default 1; times are wall times, so keep 1 when they matter)
#   Z3         an SMT solver binary that reads an SMT-LIB 2 file. If set, every rule set that
#              reached the fallback is also written as the plain formula (`cursor synth --smt2`)
#              and given to it, with Z3_LIMIT seconds (default 60). A verdict that differs from
#              the fallback's makes the script fail.
#   RAW        a file that receives one tab-separated line per input (the fields of
#              `cursor synth --summary` after the cell and the seed, then the solver's verdict
#              and time)
#
# One line per cell. Inputs are counted by outcome:
#   acyclic  the stringent rules gave the order; the fallback did not run
#   decomp   fallback: the decomposition by the stringent rules left nothing to search
#   greedy   fallback: the greedy order settled every remaining component
#   solver   fallback: the solver ran and found an order
#   none     fallback: no safe order exists (exit code 5)
#   other    no answer: the analysis exceeded a budget or LIMIT, an end is unsafe, or the
#            fallback's conflict budget ran out
# The next seven columns are sums over the inputs of the cell on which the fallback ran: updates
# that occur in a rule and rules; the same inside cyclic components after the decomposition;
# the same handed to the solver; solver conflicts. Then the longest fallback time and the median
# synthesis time (the engine call, fallback included) of the inputs that have rules, in seconds.
# With Z3: inputs on which it agrees, inputs on which it ran out of time, and its longest time.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

# One input: generate, synthesize, optionally ask the reference solver; one line on stdout.
if [ "${1:-}" = "--one" ]; then
    shift
    index="$1" group="$2" sc="$3" topo="$4" param="$5" seed="$6"
    dir="$(mktemp -d "$FALLBACK_TMP/run.XXXXXX")"
    trap 'rm -rf "$dir"' EXIT
    gen_flags=()
    case "$group:$param" in
        igp:*) gen_flags=(--flows "$param") ;;
        bgp:both) gen_flags=(--primary-prefix) ;;
        bgp:waypoint) gen_flags=(--primary-prefix --waypoints-only) ;;
    esac
    empty="-	-	-	-"
    nofb="-	-	-	-	-	-	-	-"
    code=0
    "$FALLBACK_CURSOR" gen "$sc" --topology "$topo" --seed "$seed" \
        ${gen_flags[@]+"${gen_flags[@]}"} -o "$dir/in.json" 2>"$dir/gen.err" || code=$?
    if [ "$code" -ne 0 ]; then
        sed "s/^/    $sc $topo $param seed $seed: /" "$dir/gen.err" >&2
        printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\tgen:%s\t-\t%s\t-\t-\n' \
            "$index" "$group" "$sc" "$topo" "$param" "$seed" "$empty" "$code" "$nofb"
        exit 0
    fi
    code=0
    timeout "$FALLBACK_LIMIT" "$FALLBACK_CURSOR" synth "$dir/in.json" --summary \
        --fallback-search solver -o "$dir/out.json" 2>"$dir/synth.err" || code=$?
    line="$(grep '^summary' "$dir/synth.err" || true)"
    if [ -z "$line" ]; then
        # Stopped by the time limit (124) or before the summary was printed.
        line="summary	$empty	$code	-	$nofb"
    fi
    fb="$(cut -f8 <<<"$line")"
    verdict=-
    secs=-
    if [ -n "$FALLBACK_Z3" ] && [ "$fb" != "-" ]; then
        timeout "$FALLBACK_LIMIT" "$FALLBACK_CURSOR" synth "$dir/in.json" \
            --smt2 "$dir/rules.smt2" -o "$dir/out.json" >/dev/null 2>&1 || true
        start="$(date +%s.%N)"
        verdict="$(timeout "$FALLBACK_Z3_LIMIT" "$FALLBACK_Z3" "$dir/rules.smt2" 2>/dev/null |
            head -n 1 || true)"
        secs="$(awk -v a="$start" -v b="$(date +%s.%N)" 'BEGIN { printf "%.3f", b - a }')"
        case "$verdict" in
            sat | unsat) ;;
            *) verdict=over ;;
        esac
    fi
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
        "$index" "$group" "$sc" "$topo" "$param" "$seed" "${line#summary	}" "$verdict" "$secs"
    exit 0
fi

group="${1:-}"
case "$group" in
    igp)
        scenarios=(double-igp halve-igp)
        topologies=(abilene ba:50:2 ba:100:3)
        params=(1 5 10 20 50)
        ;;
    bgp)
        scenarios=(fm2scrr scrr2fm fm2mcrr mcrr2fm fm2msrr acquisition split)
        topologies=(abilene ba:100:3 ba:200:3 ba:450:3 ba:1000:3)
        params=(reach both waypoint)
        ;;
    *)
        echo "usage: scripts/fallback.sh igp|bgp" >&2
        exit 2
        ;;
esac
if [ -n "${SCENARIOS:-}" ]; then
    read -r -a scenarios <<<"$SCENARIOS"
fi
if [ -n "${TOPOLOGIES:-}" ]; then
    read -r -a topologies <<<"$TOPOLOGIES"
fi
seeds="${SEEDS:-20}"
big_seeds="${BIG_SEEDS:-5}"

# Build once, then call the binary directly so that cargo's own time is not measured.
(cd "$root" && cargo build --release --quiet -p cursor-cli)
target_dir="${CARGO_TARGET_DIR:-target}"
case "$target_dir" in
    /*) ;;
    *) target_dir="$root/$target_dir" ;;
esac
export FALLBACK_CURSOR="$target_dir/release/cursor"
if [ ! -x "$FALLBACK_CURSOR" ]; then
    echo "fallback.sh: binary not found at $FALLBACK_CURSOR" >&2
    exit 1
fi
export FALLBACK_LIMIT="${LIMIT:-60}"
export FALLBACK_Z3="${Z3:-}"
export FALLBACK_Z3_LIMIT="${Z3_LIMIT:-60}"
FALLBACK_TMP="$(mktemp -d)"
export FALLBACK_TMP
trap 'rm -rf "$FALLBACK_TMP"' EXIT

index=0
for sc in "${scenarios[@]}"; do
    for topo in "${topologies[@]}"; do
        count="$seeds"
        case "$topo" in
            ba:450:3 | ba:1000:3) count="$big_seeds" ;;
        esac
        for param in "${params[@]}"; do
            # A primary prefix does not apply to these two scenarios.
            case "$sc:$param" in
                acquisition:both | acquisition:waypoint | split:both | split:waypoint) continue ;;
            esac
            for seed in $(seq 0 $((count - 1))); do
                index=$((index + 1))
                printf '%s %s %s %s %s %s\n' "$index" "$group" "$sc" "$topo" "$param" "$seed"
            done
        done
    done
done >"$FALLBACK_TMP/jobs"

xargs -P "${JOBS:-1}" -L 1 "${BASH_SOURCE[0]}" --one <"$FALLBACK_TMP/jobs" |
    sort -n >"$FALLBACK_TMP/raw"
if [ -n "${RAW:-}" ]; then
    cut -f2- "$FALLBACK_TMP/raw" >"$RAW"
fi

# Fields of a raw line: 1 index, 2 group, 3 scenario, 4 topology, 5 parameter, 6 seed, 7 routers,
# 8 updates, 9 rules, 10 levels, 11 exit code, 12 synthesis time, 13 what the fallback did,
# 14 updates in rules, 15 and 16 updates and rules in cyclic components, 17 and 18 updates and
# rules handed to the solver, 19 conflicts, 20 fallback time, 21 reference verdict, 22 its time.
awk -F '\t' -v z3="$FALLBACK_Z3" '
function median(a, n,    i, j, t) {
    if (n == 0) return "-"
    for (i = 2; i <= n; i++) {
        t = a[i]
        for (j = i - 1; j >= 1 && a[j] > t; j--) a[j + 1] = a[j]
        a[j + 1] = t
    }
    return sprintf("%.4f", n % 2 ? a[(n + 1) / 2] : (a[n / 2] + a[n / 2 + 1]) / 2)
}
function row(    k, i, v, m) {
    if (cell == "") return
    m = 0
    for (i = 1; i <= nt; i++) v[++m] = times[i]
    printf fmt, sc, topo, param, inputs, n["acyclic"] + 0, n["decomposition"] + 0, \
        n["greedy"] + 0, n["solver"] + 0, n["none"] + 0, n["other"] + 0, s[14] + 0, s[9] + 0, \
        s[15] + 0, s[16] + 0, s[17] + 0, s[18] + 0, s[19] + 0, \
        (ran ? sprintf("%.4f", fbmax) : "-"), median(v, m)
    if (z3 != "") printf "  %7d %7d %9s", same, over, (ran ? sprintf("%.3f", zmax) : "-")
    printf "\n"
}
BEGIN {
    fmt = "%-11s %-9s %-8s %6s %7s %6s %6s %6s %5s %5s  %8s %9s %8s %9s %8s %9s %9s  %8s %8s"
    printf fmt, "scenario", "topology", "param", "inputs", "acyclic", "decomp", "greedy", \
        "solver", "none", "other", "updates", "rules", "cyc_upd", "cyc_rules", "slv_upd", \
        "slv_rules", "conflicts", "fb_max_s", "synth_s"
    if (z3 != "") printf "  %7s %7s %9s", "z3_same", "z3_over", "z3_max_s"
    printf "\n"
}
{
    key = $3 SUBSEP $4 SUBSEP $5
    if (key != cell) {
        row()
        cell = key; sc = $3; topo = $4; param = $5
        inputs = 0; ran = 0; fbmax = 0; nt = 0; same = 0; over = 0; zmax = 0
        split("", n); split("", s); split("", times)
    }
    inputs++
    if ($13 != "-") {
        ran++
        n[$13 == "budget" ? "other" : $13]++
        s[9] += $9
        for (i = 14; i <= 19; i++) s[i] += $i
        if ($20 > fbmax) fbmax = $20
        ours = ($13 == "none") ? "unsat" : (($13 == "budget") ? "unknown" : "sat")
        if ($21 == "over") over++
        else if ($21 == ours) same++
        else if ($21 != "-") {
            printf "fallback.sh: %s %s %s seed %s: the fallback says %s, the solver %s\n", \
                $3, $4, $5, $6, ours, $21 > "/dev/stderr"
            bad = 1
        }
        if ($22 != "-" && $22 > zmax) zmax = $22
    } else if ($11 == 0) {
        n["acyclic"]++
    } else {
        n["other"]++
    }
    if ($9 != "-" && $12 != "-") times[++nt] = $12
}
END {
    row()
    exit bad
}' "$FALLBACK_TMP/raw"
