#!/usr/bin/env python3
"""Converts the Topology Zoo's GraphML sources to the GML subset that `cursor gen` reads.

Usage: python3 -I eval/zoo_gml.py SOURCES_DIR OUT_DIR

Every `<name>.graphml` in SOURCES_DIR becomes `<name>.gml` in OUT_DIR with one `node [ id label ]`
block per node and one `edge [ source target ]` block per edge, nothing else
(`crates/cursor-scenarios/src/topology.rs`, `parse_gml`, reads only these keys). Node ids are the
numbers in the GraphML ids (`n12` or `12`) when every id has one and they are distinct, otherwise
the position of the node in the file. A node's label is the GraphML `label` attribute when the
file declares one for nodes, else the text of its yEd `NodeLabel`; quotes become apostrophes and
whitespace runs one space, since GML strings have no escapes. Direction, self-loops and parallel
edges are kept as they are: the loader treats edges as undirected and drops the rest.

The output is deterministic, so `eval/zoo.sha256` can pin it.
"""

import re
import sys
import xml.etree.ElementTree as ET
from pathlib import Path

GRAPHML = "{http://graphml.graphdrawing.org/xmlns}"
YED = "{http://www.yworks.com/xml/graphml}"


def clean_label(text):
    if text is None:
        return ""
    return re.sub(r"\s+", " ", text.replace('"', "'")).strip()


def convert(path):
    root = ET.parse(path).getroot()
    label_keys = {
        k.get("id")
        for k in root.iter(GRAPHML + "key")
        if k.get("for") == "node" and k.get("attr.name") == "label"
    }
    graph = root.find(GRAPHML + "graph")
    if graph is None:
        raise ValueError("no graph element")
    nodes = []
    for node in graph.iter(GRAPHML + "node"):
        label = None
        for data in node.findall(GRAPHML + "data"):
            if data.get("key") in label_keys:
                label = data.text
        if label is None:
            yl = node.find(".//" + YED + "NodeLabel")
            label = yl.text if yl is not None else None
        nodes.append((node.get("id"), clean_label(label)))
    numbers = []
    for raw, _ in nodes:
        m = re.fullmatch(r"n?(\d+)", raw or "")
        numbers.append(int(m.group(1)) if m else None)
    if None in numbers or len(set(numbers)) != len(numbers):
        numbers = list(range(len(nodes)))
    ident = {raw: num for (raw, _), num in zip(nodes, numbers)}
    edges = []
    for edge in graph.iter(GRAPHML + "edge"):
        s, t = edge.get("source"), edge.get("target")
        if s not in ident or t not in ident:
            raise ValueError(f"edge {s} -> {t} names an unknown node")
        edges.append((ident[s], ident[t]))
    out = ["graph [", "  directed 0"]
    for (_, label), num in zip(nodes, numbers):
        out += ["  node [", f"    id {num}", f'    label "{label}"', "  ]"]
    for s, t in edges:
        out += ["  edge [", f"    source {s}", f"    target {t}", "  ]"]
    out.append("]")
    return "\n".join(out) + "\n", len(nodes), len(edges)


def main():
    if len(sys.argv) != 3:
        print(__doc__.strip().splitlines()[2], file=sys.stderr)
        return 2
    src, dst = Path(sys.argv[1]), Path(sys.argv[2])
    dst.mkdir(parents=True, exist_ok=True)
    files = sorted(src.glob("*.graphml"))
    if not files:
        print(f"zoo_gml.py: no .graphml files in {src}", file=sys.stderr)
        return 1
    total_nodes = total_edges = 0
    for f in files:
        text, n, e = convert(f)
        (dst / (f.stem + ".gml")).write_text(text, encoding="utf-8")
        total_nodes += n
        total_edges += e
    print(f"zoo_gml.py: {len(files)} networks, {total_nodes} nodes, {total_edges} edges -> {dst}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
