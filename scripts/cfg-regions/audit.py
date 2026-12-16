#!/usr/bin/env python3
"""Read-only CFG/goto audit behind the 2026-12-17 structuring spike.

The script asks `recraft-cli` for one function's CFG and address-annotated L2
text, then reports:

* whether the CFG is reducible (dominance header for every SCC / no non-back
  DFS retreating edges);
* how each emitted `goto` relates to the CFG (loop back edge, same-SCC cross
  edge, or cross-SCC shared-tail edge), and whether it jumps into a deeper,
  same, or shallower indentation;
* the cost of the bounded local clone plan from plan.py.
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from collections import Counter
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import plan as planner  # noqa: E402

LINE_WITH_INDENT = re.compile(r"^(0x[0-9a-fA-F]+) (.*)$")


def dominators_and_sccs(entry: int, succ, pred, n: int):
    seen = {entry}
    stack = [entry]
    while stack:
        u = stack.pop()
        for v in succ[u]:
            if v not in seen:
                seen.add(v)
                stack.append(v)
    nodes = set(seen)
    dom = {entry: {entry}}
    for v in seen:
        if v != entry:
            dom[v] = set(nodes)
    changed = True
    while changed:
        changed = False
        for v in seen:
            if v == entry:
                continue
            new = set(nodes)
            for p in pred[v]:
                if p in nodes:
                    new &= dom[p]
            new.add(v)
            if new != dom[v]:
                dom[v] = new
                changed = True
    # Tarjan SCC
    sys.setrecursionlimit(max(10000, n * 4))
    index = {}
    low = {}
    on = {}
    st = []
    comps = []
    ctr = [0]

    def strong(v):
        index[v] = low[v] = ctr[0]
        ctr[0] += 1
        st.append(v)
        on[v] = True
        for w in succ[v]:
            if w not in nodes:
                continue
            if w not in index:
                strong(w)
                low[v] = min(low[v], low[w])
            elif on.get(w):
                low[v] = min(low[v], index[w])
        if low[v] == index[v]:
            comp = []
            while True:
                w = st.pop()
                on[w] = False
                comp.append(w)
                if w == v:
                    break
            comps.append(comp)

    for v in seen:
        if v not in index:
            strong(v)
    scc_id = {}
    nontrivial = 0
    irreducible = 0
    largest = 0
    for ci, comp in enumerate(comps):
        non_triv = len(comp) > 1 or (len(comp) == 1 and comp[0] in succ[comp[0]])
        if not non_triv:
            scc_id[comp[0]] = ci
            continue
        nontrivial += 1
        largest = max(largest, len(comp))
        scc_id.update({v: ci for v in comp})
        if not any(all(h in dom[v] for v in comp) for h in comp):
            irreducible += 1
    back_edges = [(u, v) for u in seen for v in succ[u] if v in dom[u]]
    return dom, scc_id, nontrivial, largest, irreducible, back_edges


def audit(cli: str, project: str, addr: str, budget_blocks: int, budget_insns: int) -> dict:
    cfg = planner.parse_cfg(cli, project, addr)
    succ, pred = planner.build_graph(cfg)
    n = len(cfg["blocks"])
    entry = cfg.get("entry", 0)
    dom, scc_id, nontrivial, largest, irreducible, back_edges = dominators_and_sccs(
        entry, succ, pred, n
    )
    starts = {int(b["start"], 16): b["index"] for b in cfg["blocks"]}
    block_starts = [int(b["start"], 16) for b in cfg["blocks"]]
    text = planner.run_cli(
        cli, ["decompile", project, "--addr", addr, "--l2", "--addresses"]
    )
    lines = []
    for row in text.splitlines():
        m = LINE_WITH_INDENT.match(row)
        if m:
            lines.append((int(m.group(1), 16), m.group(2)))
    labels = {}
    for idx, (_, body) in enumerate(lines):
        m = planner.LABEL_RE.search(body)
        if m:
            labels[int(m.group(1), 16)] = (idx, len(body) - len(body.lstrip()))
    rows = []
    for idx, (pc, body) in enumerate(lines):
        m = planner.GOTO_RE.search(body)
        if not m:
            continue
        target_addr = int(m.group(1) or m.group(2), 16)
        src = planner.block_at(cfg, pc)
        tgt = starts.get(target_addr)
        if src is None or tgt is None:
            continue
        if tgt in dom[src]:
            relation = "loop-back-to-dominator"
        elif scc_id.get(src) == scc_id.get(tgt):
            relation = "same-SCC-cross"
        else:
            relation = "cross-SCC-shared-tail"
        label_idx, label_indent = labels.get(target_addr, (-1, -1))
        indent = len(body) - len(body.lstrip())
        delta = label_indent - indent
        rows.append(
            {
                "line": idx + 1,
                "src": src,
                "target": tgt,
                "conditional": body.strip().startswith("if "),
                "addr_dir": "backward" if block_starts[tgt] <= block_starts[src] else "forward",
                "text_dir": "backward" if label_idx < idx else "forward",
                "indent": "deeper" if delta > 0 else "shallower" if delta < 0 else "same",
                "relation": relation,
                "target_insns": cfg["blocks"][tgt].get("insns", 1),
                "target_preds": len(pred[tgt]),
            }
        )
    plan_gotos = [
        {"line": r["line"], "src": r["src"], "target": r["target"],
         "conditional": r["conditional"], "text": ""}
        for r in rows
    ]
    plans = planner.plan_function(cfg, plan_gotos, budget_blocks, budget_insns)
    stats = planner.summary(plans, budget_blocks, budget_insns)
    return {
        "function": cfg.get("function"),
        "blocks": n,
        "edges": sum(len(v) for v in succ),
        "nontrivial_sccs": nontrivial,
        "largest_scc": largest,
        "back_edges": len(back_edges),
        "irreducible_sccs": irreducible,
        "goto_count": len(rows),
        "conditional": sum(1 for r in rows if r["conditional"]),
        "unconditional": sum(1 for r in rows if not r["conditional"]),
        "addr_backward": sum(1 for r in rows if r["addr_dir"] == "backward"),
        "text_backward": sum(1 for r in rows if r["text_dir"] == "backward"),
        "relations": dict(Counter(r["relation"] for r in rows)),
        "indent": dict(Counter(r["indent"] for r in rows)),
        "unique_targets": len({r["target"] for r in rows}),
        "target_multi_pred": sum(1 for r in rows if r["target_preds"] > 1),
        "target_insns_le_8": sum(1 for r in rows if r["target_insns"] <= 8),
        "target_insns_median": sorted(r["target_insns"] for r in rows)[len(rows) // 2] if rows else 0,
        "clone_plan": stats,
    }


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--cli", default="target/debug/recraft-cli.exe")
    ap.add_argument("--project", default=".tmp/w3-notepad.rcraft")
    ap.add_argument("--addr", action="append", required=True)
    ap.add_argument("--budget-blocks", type=int, default=16)
    ap.add_argument("--budget-insns", type=int, default=64)
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()
    results = [
        audit(args.cli, args.project, addr, args.budget_blocks, args.budget_insns)
        for addr in args.addr
    ]
    if args.json:
        print(json.dumps(results, ensure_ascii=False, indent=2))
        return
    print("| function | blocks/edges | nontrivial SCC(max) | back edges | irreducible SCCs | gotos | cond/uncond | addr/text backward | cross-SCC/same-SCC/loop-back | indent deep/same/shallower | target insns median(<=8) | local-clone accepted/total |")
    print("|---|---|---|---|---|---|---|---|---|---|---|---|")
    for r in results:
        rel = r["relations"]
        ind = r["indent"]
        cp = r["clone_plan"]
        print(
            f"| {r['function']} | {r['blocks']}/{r['edges']} | {r['nontrivial_sccs']} ({r['largest_scc']}) | "
            f"{r['back_edges']} | {r['irreducible_sccs']} | {r['goto_count']} | "
            f"{r['conditional']}/{r['unconditional']} | {r['addr_backward']}/{r['text_backward']} | "
            f"{rel.get('cross-SCC-shared-tail', 0)}/{rel.get('same-SCC-cross', 0)}/{rel.get('loop-back-to-dominator', 0)} | "
            f"{ind.get('deeper', 0)}/{ind.get('same', 0)}/{ind.get('shallower', 0)} | "
            f"{r['target_insns_median']} ({r['target_insns_le_8']}/{r['goto_count']}) | "
            f"{cp['accepted']}/{cp['gotos']} |"
        )


if __name__ == "__main__":
    main()
