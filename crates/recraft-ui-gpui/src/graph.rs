// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Function graph (ADR-016 S6).
//!
//! Layered layout over `recraft_analysis::Cfg`: rank = longest path from the
//! entry over forward edges, one column per rank, blocks stacked in address
//! order. Edges are drawn as orthogonal elbows behind the block cards (no
//! custom canvas API needed yet); back edges take a left-side gutter so they do
//! not cross the forward flow.

use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Entity, TestSupportExt, div, px, rgb};

use recraft_analysis::{Cfg, EdgeKind};
use recraft_common::Address;

use crate::workspace::Workspace;

pub const NODE_W: f32 = 240.0;
pub const COL_GAP: f32 = 48.0;
pub const ROW_GAP: f32 = 18.0;
pub const LINE_H: f32 = 15.0;
pub const HEAD_H: f32 = 20.0;

#[derive(Clone, Debug)]
pub struct Node {
    pub block: usize,
    pub addr: Address,
    pub title: String,
    pub lines: Vec<String>,
    pub x: f32,
    pub y: f32,
    pub h: f32,
}

impl Node {
    fn bottom(&self) -> f32 {
        self.y + self.h
    }
    fn mid_y(&self) -> f32 {
        self.y + self.h / 2.0
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub kind: EdgeKind,
}

#[derive(Default)]
pub struct GraphData {
    pub nodes: Vec<Node>,
    pub truncated: bool,
    pub edges: Vec<Edge>,
    pub function: Option<Address>,
    pub width: f32,
    pub height: f32,
}

/// Lay out a CFG. Nodes keep block order; ranks come from longest-path
/// relaxation, which converges in at most `blocks` passes.
pub fn layout(cfg: &Cfg) -> GraphData {
    let n = cfg.blocks.len();
    if n == 0 {
        return GraphData::default();
    }
    // Thousands of blocks would build tens of thousands of elements per frame;
    // the pane says so instead of hanging the UI.
    if n > 400 {
        return GraphData {
            function: Some(cfg.function),
            truncated: true,
            ..GraphData::default()
        };
    }
    let mut rank = vec![0usize; n];
    for _ in 0..n {
        let mut changed = false;
        for block in &cfg.blocks {
            let next = rank[block.index] + 1;
            for (target, _) in &block.edges {
                // Only edges that go forward in address space set the rank; a back
                // edge would otherwise inflate its target on every pass.
                let forward = cfg
                    .blocks
                    .get(*target)
                    .is_some_and(|to| to.start.0 > block.start.0);
                if forward && *target != block.index && rank[*target] < next {
                    rank[*target] = next;
                    changed = true;
                }
            }
        }
        if !changed {
            break;
        }
    }

    let columns = rank.iter().copied().max().unwrap_or(0) + 1;
    let mut per_column = vec![0usize; columns];
    let mut nodes = Vec::with_capacity(n);
    for block in &cfg.blocks {
        let col = rank[block.index].min(columns - 1);
        let row = per_column[col];
        per_column[col] += 1;

        let shown: Vec<String> = block
            .insns
            .iter()
            .take(6)
            .map(|insn| insn.text.clone())
            .collect();
        let more = block.insns.len().saturating_sub(shown.len());
        let mut lines = shown;
        if more > 0 {
            lines.push(format!("… 还有 {more} 条"));
        }
        let h = HEAD_H + lines.len() as f32 * LINE_H + 8.0;
        nodes.push(Node {
            block: block.index,
            addr: block.start,
            title: format!("loc_{:X}  ({} 条)", block.start.0, block.insns.len()),
            lines,
            x: col as f32 * (NODE_W + COL_GAP) + 24.0,
            y: row as f32 * 0.0 + 20.0,
            h,
        });
    }

    // Stack each column by cumulative height instead of a fixed row pitch.
    for col in 0..columns {
        let mut y = 20.0;
        for node in nodes
            .iter_mut()
            .filter(|node| rank[node.block].min(columns - 1) == col)
        {
            node.y = y;
            y = node.bottom() + ROW_GAP;
        }
    }

    let mut edges = Vec::new();
    for block in &cfg.blocks {
        for (target, kind) in &block.edges {
            if *target < n {
                edges.push(Edge {
                    from: block.index,
                    to: *target,
                    kind: *kind,
                });
            }
        }
    }

    let width = nodes.iter().map(|node| node.x + NODE_W).fold(0.0, f32::max) + 24.0;
    let height = nodes.iter().map(Node::bottom).fold(0.0, f32::max) + 20.0;
    GraphData {
        nodes,
        edges,
        truncated: false,
        function: Some(cfg.function),
        width,
        height,
    }
}

fn edge_color(kind: EdgeKind) -> u32 {
    match kind {
        EdgeKind::Taken => 0x7fb26a,
        EdgeKind::NotTaken => 0xd06a6a,
        EdgeKind::Fallthrough => 0x5a6a7a,
        EdgeKind::Unconditional => 0x569cd6,
        EdgeKind::JumpTable => 0xd0a020,
    }
}

/// One 1-2 px line segment.
fn seg(x: f32, y: f32, w: f32, h: f32, color: u32) -> AnyElement {
    div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w.max(1.0)))
        .h(px(h.max(1.0)))
        .bg(rgb(color))
        .into_any_element()
}

/// The graph pane: edges behind, block cards on top; a card click follows the
/// block's address in the listing.
pub fn pane(data: &GraphData, workspace: Entity<Workspace>) -> AnyElement {
    if data.truncated {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(0xd0a020))
            .child("函数超过 400 个基本块，图视图暂不绘制（S6 的后续：分块/延迟布局）")
            .into_any_element();
    }
    if data.nodes.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(0x98a2b3))
            .child("图形：空（未打开工程，或当前地址不在函数内）")
            .into_any_element();
    }

    let mut children: Vec<AnyElement> = Vec::new();
    let header = div()
        .absolute()
        .left(px(8.0))
        .top(px(2.0))
        .text_size(px(11.0))
        .text_color(rgb(0x98a2b3))
        .child(match data.function {
            Some(addr) => format!(
                "函数 {:X} · {} 块 · {} 条边",
                addr.0,
                data.nodes.len(),
                data.edges.len()
            ),
            None => format!("{} 块", data.nodes.len()),
        });
    children.push(header.into_any_element());
    for edge in &data.edges {
        let (Some(from), Some(to)) = (data.nodes.get(edge.from), data.nodes.get(edge.to)) else {
            continue;
        };
        let color = edge_color(edge.kind);
        if to.x > from.x + NODE_W / 2.0 {
            // Forward edge: right side of the source, left side of the target.
            let sx = from.x + NODE_W;
            let sy = from.mid_y();
            let tx = to.x;
            let ty = to.mid_y();
            let mid = (sx + tx) / 2.0;
            children.push(seg(sx, sy, mid - sx, 2.0, color));
            children.push(seg(mid, sy.min(ty), 2.0, (ty - sy).abs(), color));
            children.push(seg(mid, ty, tx - mid, 2.0, color));
        } else {
            // Back edge: left-side gutter.
            let sx = from.x;
            let sy = from.mid_y();
            let tx = to.x + NODE_W;
            let ty = to.mid_y();
            let gutter = (from.x.min(to.x) - 16.0).max(2.0);
            children.push(seg(gutter, sy, sx - gutter, 2.0, color));
            children.push(seg(gutter, sy.min(ty), 2.0, (ty - sy).abs(), color));
            children.push(seg(tx - 0.0, ty, gutter - tx + 0.0, 2.0, color));
        }
    }

    for node in &data.nodes {
        let ws = workspace.clone();
        let addr = node.addr;
        let mut card = div()
            .id(("graph-node", node.block))
            .test_support()
            .absolute()
            .left(px(node.x))
            .top(px(node.y))
            .w(px(NODE_W))
            .h(px(node.h))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(0x181c22))
            .border_1()
            .border_color(rgb(0x2f3742))
            .rounded_sm()
            .text_size(px(11.0))
            .font_family("Consolas")
            .cursor_pointer()
            .on_mouse_down(gpui_kit::MouseButton::Left, move |_e, _window, cx| {
                ws.update(cx, |workspace, cx| workspace.jump_to(addr, cx));
            })
            .child(
                div()
                    .h(px(HEAD_H))
                    .px_2()
                    .flex()
                    .items_center()
                    .bg(rgb(0x20262e))
                    .text_color(rgb(0x40cde0))
                    .whitespace_nowrap()
                    .child(node.title.clone()),
            );
        for line in &node.lines {
            card = card.child(
                div()
                    .h(px(LINE_H))
                    .px_2()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(rgb(0xc8ccd2))
                    .child(line.clone()),
            );
        }
        children.push(card.into_any_element());
    }

    div()
        .size_full()
        .relative()
        .overflow_hidden()
        .child(
            div()
                .relative()
                .w(px(data.width))
                .h(px(data.height))
                .children(children),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use recraft_analysis::{BasicBlock, Cfg, EdgeKind};

    fn block(index: usize, edges: Vec<(usize, EdgeKind)>) -> BasicBlock {
        BasicBlock {
            index,
            start: Address(0x1000 + index as u64 * 0x10),
            end: Address(0x1000 + index as u64 * 0x10 + 0x10),
            insns: Vec::new(),
            edges,
        }
    }

    #[test]
    fn ranks_follow_forward_edges_and_ignore_back_edges() {
        let cfg = Cfg {
            function: Address(0x1000),
            entry: 0,
            blocks: vec![
                block(0, vec![(1, EdgeKind::Unconditional)]),
                block(1, vec![(2, EdgeKind::Taken), (3, EdgeKind::NotTaken)]),
                block(2, vec![(3, EdgeKind::Unconditional)]),
                block(3, vec![(1, EdgeKind::Unconditional)]),
            ],
            external: Vec::new(),
            jump_tables: Default::default(),
        };
        let data = layout(&cfg);
        assert_eq!(data.nodes.len(), 4);
        assert_eq!(data.edges.len(), 5);
        let x = |i: usize| data.nodes[i].x;
        assert_eq!(x(0), 24.0);
        assert!(x(1) > x(0));
        assert!(x(2) > x(1));
        assert!(x(3) > x(2));
        assert!(data.width > x(3));
    }
}
