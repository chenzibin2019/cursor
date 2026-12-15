#!/usr/bin/env bash
# Fetches the Internet Topology Zoo (261 networks) and converts it to the GML that
# `cursor gen --topology gml:<path>` reads (docs/evaluation.md, "Topologies").
#
# Source: the zoo's GraphML sources in a public mirror, pinned to one commit. The files are not
# redistributed: they land in eval/data/ (git-ignored), and eval/zoo.sha256 (committed) pins the
# converted result, so a run elsewhere reads the same 261 files.
#
# Usage: eval/fetch-zoo.sh
#   ZOO_SRC  an existing clone of the mirror to use instead of cloning into eval/data/zoo-src
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo=https://github.com/sk2/topologyzoo
commit=e278b1bdaafea5dac33883bf9c97401db4cd7347
src="${ZOO_SRC:-$root/eval/data/zoo-src}"
dst="$root/eval/data/zoo"

if [ ! -d "$src/.git" ]; then
    mkdir -p "$(dirname "$src")"
    # Cloned from / so that no entry of the current directory can be taken for the address.
    (cd / && GIT_LFS_SKIP_SMUDGE=1 git clone --quiet "$repo" "$src")
fi
if [ "$(git -C "$src" rev-parse HEAD)" != "$commit" ]; then
    git -C "$src" fetch --quiet --depth 1 origin "$commit"
    git -C "$src" checkout --quiet --detach "$commit"
fi

rm -rf "$dst"
python3 -I "$root/eval/zoo_gml.py" "$src/sources" "$dst"
if [ -f "$root/eval/zoo.sha256" ]; then
    (cd "$dst" && sha256sum --check --quiet "$root/eval/zoo.sha256")
    echo "fetch-zoo.sh: $(wc -l <"$root/eval/zoo.sha256") files match eval/zoo.sha256"
else
    (cd "$dst" && sha256sum -- *.gml) >"$root/eval/zoo.sha256"
    echo "fetch-zoo.sh: wrote eval/zoo.sha256"
fi
