#!/usr/bin/env python3
"""Spike planner: bounded local node splitting over an emitted CFG and its gotos.

This is deliberately a *planner*, not an emitter.  It reads the CFG that
`recraft-cli cfg --json` reports and the `goto loc_...` lines that the current
emitter produces (`decompile --l2 --addresses`), then asks a narrow question:

    for a goto edge s -> t, can we copy the region reachable from t up to s's
    immediate postdominator J into s, replacing that one goto by a local edge?

The copied region is accepted only when it is closed (all outgoing edges stay
in the region or go to J), acyclic, and within a block/instruction budget.
The transform below materialises the copies and checks the structural
invariants the real emitter would need; it does not claim that the current
text emitter can emit them without further work.
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

LINE_RE = re.compile(r"^(0x[0-9a-fA-F]+)\s+(.*)$")
GOTO_RE = re.compile(r"goto (?:loc_([0-9a-fA-F]+)|0x([0-9a-fA-F]+));")
LABEL_RE = re.compile(r"^\s*loc_([0-9a-fA-F]+):")


def run_cli(cli: str, args: list[str]) -> str:
    proc = subprocess.run(
        [cli, *args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )
    if proc.returncode != 0:
        raise SystemExit(
            f"recraft-cli {' '.join(args)} failed ({proc.returncode}):\n{proc.stderr}"
        )
    return proc.stdout


def parse_cfg(cli: str, project: str, addr: str) -> dict:
    return json.loads(run_cli(cli, ["cfg", project, "--addr", addr, "--json"]))


def block_at(cfg: dict, addr: int) -> int | None:
    starts = {int(b["start"], 16): b["index"] for b in cfg["blocks"]}
    if addr in starts:
        return starts[addr]
    for b in cfg["blocks"]:
        if int(b["start"], 16) <= addr < int(b["end"], 16):
            return b["index"]
    return None


def parse_gotos(cli: str, project: str, addr: str, cfg: dict) -> list[dict]:
    text = run_cli(cli, ["decompile", project, "--addr", addr, "--l2", "--addresses"])
    starts = {int(b["start"], 16): b["index"] for b in cfg["blocks"]}
    lines = []
    for row in text.splitlines():
        m = LINE_RE.match(row)
        if m:
            lines.append((int(m.group(1), 16), m.group(2)))
    gotos = []
    for line_no, (pc, body) in enumerate(lines, 1):
        m = GOTO_RE.search(body)
        if not m:
            continue
        target = int(m.group(1) or m.group(2), 16)
        src = block_at(cfg, pc)
        tgt = starts.get(target)
        if src is None or tgt is None:
            continue
        gotos.append(
            {
                "line": line_no,
                "src": src,
                "target": tgt,
                "conditional": body.strip().startswith("if "),
                "text": body.strip(),
            }
        )
    return gotos


def build_graph(cfg: dict) -> tuple[list[list[int]], list[list[int]]]:
    n = len(cfg["blocks"])
    succ = [[] for _ in range(n)]
    pred = [[] for _ in range(n)]
    for b in cfg["blocks"]:
        i = b["index"]
        for e in b.get("edges", []):
            t = e["target"]
            if t not in succ[i]:
                succ[i].append(t)
                pred[t].append(i)
    return succ, pred


def immediate_postdominators(cfg: dict, succ, pred) -> list[int | None]:
    n = len(cfg["blocks"])
    entry = cfg.get("entry", 0)
    seen = {entry}
    work = [entry]
    while work:
        u = work.pop()
        for v in succ[u]:
            if v not in seen:
                seen.add(v)
                work.append(v)
    exits = [v for v in seen if not succ[v]]
    post_roots = set(exits)
    pdom = {
        v: ({v, -1} if v in post_roots else set(seen) | {-1})
        for v in seen
    }
    changed = True
    while changed:
        changed = False
        for v in seen:
            if v in post_roots:
                continue
            outs = [s for s in succ[v] if s in seen]
            if not outs:
                continue
            new = set(seen) | {-1}
            for s in outs:
                new &= pdom[s]
            new.add(v)
            if new != pdom[v]:
                pdom[v] = new
                changed = True
    ipdom: list[int | None] = [None] * n
    for v in seen:
        cand = [x for x in pdom[v] if x >= 0 and x != v]
        if cand:
            ipdom[v] = min(cand, key=lambda x: len(pdom[x]))
    return ipdom


def has_cycle(succ, nodes: set[int]) -> bool:
    color: dict[int, int] = {}

    def visit(u: int) -> bool:
        color[u] = 1
        for v in succ[u]:
            if v not in nodes:
                continue
            if color.get(v) == 1:
                return True
            if color.get(v, 0) == 0 and visit(v):
                return True
        color[u] = 2
        return False

    return any(color.get(u, 0) == 0 and visit(u) for u in nodes)


def plan_goto(cfg: dict, succ, ipdom, goto: dict, budget_blocks: int, budget_insns: int) -> dict:
    src, target = goto["src"], goto["target"]
    join = ipdom[src]
    plan = {**goto, "join": join, "region": [], "insns": 0, "status": "rejected", "reason": ""}
    if join is None:
        plan["reason"] = "source has no concrete join"
        return plan
    if target == join:
        plan["reason"] = "target-is-join (no copy needed; emitter should fall through)"
        return plan
    region = {target}
    stack = [target]
    while stack:
        u = stack.pop()
        if u == join:
            continue
        for v in succ[u]:
            if v != join and v not in region:
                region.add(v)
                stack.append(v)
    closed = all(v in region or v == join for u in region for v in succ[u])
    insns = sum(cfg["blocks"][u].get("insns", 1) for u in region)
    plan.update(region=sorted(region), insns=insns)
    if not closed:
        plan["reason"] = "region not closed at join"
    elif has_cycle(succ, region):
        plan["reason"] = "region contains a cycle (not handled by this acyclic prototype)"
    elif len(region) > budget_blocks:
        plan["reason"] = f"region exceeds {budget_blocks}-block budget"
    elif insns > budget_insns:
        plan["reason"] = f"region exceeds {budget_insns}-instruction budget"
    else:
        plan["status"] = "accepted"
    return plan


def plan_function(cfg: dict, gotos: list[dict], budget_blocks: int, budget_insns: int) -> list[dict]:
    succ, pred = build_graph(cfg)
    ipdom = immediate_postdominators(cfg, succ, pred)
    plans = []
    for goto in gotos:
        plan = plan_goto(cfg, succ, ipdom, goto, budget_blocks, budget_insns)
        plans.append(plan)
    return plans


def apply_plans(cfg: dict, plans: list[dict]) -> tuple[dict, dict]:
    """Materialise accepted, non-covered plans as cloned blocks and verify shape."""
    source = json.loads(json.dumps(cfg))
    blocks = source["blocks"]
    succ, _ = build_graph(cfg)
    accepted = [p for p in plans if p["status"] == "accepted"]
    next_index = len(blocks)
    replacement: dict[tuple[int, int], int] = {}
    removed: set[tuple[int, int]] = set()
    clone_edges: dict[int, list[int]] = {}
    clone_of: dict[int, int] = {}
    for plan in accepted:
        src, target, join = plan["src"], plan["target"], plan["join"]
        region = set(plan["region"])
        local = {u: next_index + k for k, u in enumerate(plan["region"])}
        next_index += len(plan["region"])
        for u, clone in local.items():
            clone_of[clone] = u
            blocks.append(
                {
                    "index": clone,
                    "start": blocks[u]["start"],
                    "end": blocks[u]["end"],
                    "insns": blocks[u].get("insns", 1),
                    "edges": [],
                    "clone_of": u,
                }
            )
        for u, clone in local.items():
            out = []
            for v in succ[u]:
                if v in region:
                    out.append(local[v])
                elif v == join:
                    out.append(join)
                else:
                    raise AssertionError(f"clone region not closed: {u} -> {v}")
            blocks[clone]["edges"] = [{"target": v, "kind": "clone"} for v in out]
            clone_edges[clone] = out
        removed.add((src, target))
        replacement[(src, target)] = local[target]
    # Rewrite original edges for each accepted replacement.
    for b in blocks:
        if "clone_of" in b:
            continue
        new_edges = []
        for e in b["edges"]:
            key = (b["index"], e["target"])
            if key in removed:
                if key in replacement:
                    new_edges.append({"target": replacement[key], "kind": "clone"})
                # replaced; original edge is dropped
            else:
                new_edges.append(e)
        b["edges"] = new_edges
    verify_transform(cfg, source, accepted, clone_of, removed, replacement, succ)
    return source, {
        "original_blocks": len(cfg["blocks"]),
        "transformed_blocks": len(blocks),
        "accepted_gotos": len(accepted),
        "cloned_blocks": sum(len(p["region"]) for p in accepted),
    }


def verify_transform(cfg, transformed, accepted, clone_of, removed, replacement, orig_succ):
    by_index = {b["index"]: b for b in transformed["blocks"]}
    tsucc = {}
    for b in transformed["blocks"]:
        tsucc[b["index"]] = {e["target"] for e in b["edges"]}
    for b in transformed["blocks"]:
        if "clone_of" in b:
            u = b["clone_of"]
            # Every clone edge projects to a real original edge of the cloned block.
            for v in tsucc[b["index"]]:
                assert v in by_index
                original_v = by_index[v].get("clone_of", v)
                assert original_v in orig_succ[u], (u, v, original_v)
            assert len(tsucc[b["index"]]) == len(orig_succ[u])
    for (src, target), clone in replacement.items():
        assert clone in tsucc[src], (src, target, clone)
        assert clone_of[clone] == target
        assert target not in tsucc[src] or any(
            e["target"] == target and e["kind"] != "clone" for e in by_index[src]["edges"]
        )
    # Every original edge not replaced survives; every accepted goto edge now goes local.
    for (src, target) in removed:
        assert target not in tsucc[src], f"replaced goto {src}->{target} still present"
    for u in range(len(cfg["blocks"])):
        expected = set(orig_succ[u])
        for t in list(expected):
            if (u, t) in removed:
                expected.remove(t)
                expected.add(replacement[(u, t)])
        assert tsucc[u] == expected, (u, tsucc[u], expected)


def summary(plans: list[dict], budget_blocks: int, budget_insns: int) -> dict:
    accepted = [p for p in plans if p["status"] == "accepted"]
    rejected = [p for p in plans if p["status"] == "rejected"]
    reasons = {}
    for p in rejected:
        key = "cycle" if "cycle" in p["reason"] else "target-is-join" if "target-is-join" in p["reason"] else "budget" if "exceeds" in p["reason"] else "other"
        reasons[key] = reasons.get(key, 0) + 1
    return {
        "gotos": len(plans),
        "accepted": len(accepted),
        "rejected": reasons,
        "cloned_blocks": sum(len(p["region"]) for p in accepted),
        "cloned_insns": sum(p["insns"] for p in accepted),
        "max_region_blocks": max((len(p["region"]) for p in accepted), default=0),
    }


def selftest():
    # 0 -> 1 | 2; 1 -> 3; 2 --goto--> 1; 1 region {1} ends at 3.
    cfg = {
        "entry": 0,
        "blocks": [
            {"index": 0, "start": "0x1000", "end": "0x1010", "insns": 2,
             "edges": [{"target": 1, "kind": "taken"}, {"target": 2, "kind": "not-taken"}]},
            {"index": 1, "start": "0x1010", "end": "0x1020", "insns": 3,
             "edges": [{"target": 3, "kind": "fallthrough"}]},
            {"index": 2, "start": "0x1020", "end": "0x1030", "insns": 4,
             "edges": [{"target": 1, "kind": "jump"}]},
            {"index": 3, "start": "0x1030", "end": "0x1040", "insns": 1, "edges": []},
        ],
    }
    # The transform only needs block indices/edges; do not invoke the CLI.
    succ, pred = build_graph(cfg)
    ipdom = immediate_postdominators(cfg, succ, pred)
    plans = plan_function(cfg, [{"line": 1, "src": 2, "target": 1, "conditional": False, "text": "goto loc_1010;"}], 8, 40)
    assert plans[0]["status"] == "accepted", plans
    assert plans[0]["region"] == [1] and plans[0]["join"] == 3, plans
    transformed, stats = apply_plans(cfg, plans)
    assert stats["transformed_blocks"] == 5, stats
    assert stats["accepted_gotos"] == 1, stats
    print("selftest ok:", stats)


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--cli", default="target/debug/recraft-cli.exe")
    ap.add_argument("--project")
    ap.add_argument("--addr")
    ap.add_argument("--budget-blocks", type=int, default=64)
    ap.add_argument("--budget-insns", type=int, default=400)
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--emit-transformed", help="write the materialised clone CFG as JSON")
    args = ap.parse_args()
    if args.selftest:
        selftest()
        return
    if not args.project or not args.addr:
        ap.error("--project and --addr are required (or use --selftest)")
    cfg = parse_cfg(args.cli, args.project, args.addr)
    gotos = parse_gotos(args.cli, args.project, args.addr, cfg)
    plans = plan_function(cfg, gotos, args.budget_blocks, args.budget_insns)
    stats = summary(plans, args.budget_blocks, args.budget_insns)
    result = {"function": cfg.get("function"), "blocks": len(cfg["blocks"]), "summary": stats, "plans": plans}
    if not args.json:
        print(
            f"{cfg.get('function')}: blocks={len(cfg['blocks'])} gotos={stats['gotos']} "
            f"accepted={stats['accepted']} cloned_blocks={stats['cloned_blocks']} "
            f"cloned_insns={stats['cloned_insns']} rejected={stats['rejected']}"
        )
        for p in plans:
            if p["status"] == "accepted":
                print(
                    f"  line {p['line']}: {p['src']} -> {p['target']} join={p['join']} "
                    f"clone={p['region']} insns={p['insns']}"
                )
    if args.emit_transformed:
        transformed, tstats = apply_plans(cfg, plans)
        Path(args.emit_transformed).write_text(json.dumps(transformed, indent=2), encoding="utf-8")
        result["transform"] = tstats
        if not args.json:
            print("transform:", tstats)
    if args.json:
        print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
