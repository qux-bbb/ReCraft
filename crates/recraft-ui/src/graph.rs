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
use gpui_kit::{AnyElement, Entity, TestSupportExt, div, rgb};

use recraft_analysis::{Cfg, EdgeKind};
use recraft_common::Address;

use crate::i18n::{Lang, pick, pick_owned};
use crate::metrics::px;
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
    #[allow(dead_code)] // kept for the minimap / edge routing follow-up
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

/// Pan / zoom of the graph pane (owned by the workspace so panes stay stateless).
#[derive(Clone, Copy, Debug)]
pub struct GraphViewState {
    pub pan: (f32, f32),
    pub zoom: f32,
}

impl Default for GraphViewState {
    fn default() -> Self {
        Self {
            pan: (0.0, 0.0),
            zoom: 1.0,
        }
    }
}

/// Lay out a CFG. Nodes keep block order; ranks come from longest-path
/// relaxation, which converges in at most `blocks` passes.
pub fn layout(cfg: &Cfg, lang: Lang) -> GraphData {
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
            lines.push(pick_owned(
                lang,
                format!("… 还有 {more} 条"),
                format!("… {more} more"),
            ));
        }
        let h = HEAD_H + lines.len() as f32 * LINE_H + 8.0;
        nodes.push(Node {
            block: block.index,
            addr: block.start,
            title: pick_owned(
                lang,
                format!("loc_{:X}  ({} 条)", block.start.0, block.insns.len()),
                format!("loc_{:X}  ({} insns)", block.start.0, block.insns.len()),
            ),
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

/// The graph pane: edges behind, block cards on top; wheel pans, `Ctrl+wheel`
/// zooms, a card click follows the block's address in the listing.
pub fn pane(
    data: &GraphData,
    view: &GraphViewState,
    lang: Lang,
    workspace: Entity<Workspace>,
) -> AnyElement {
    if data.truncated {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(0xd0a020))
            .child(pick(
                lang,
                "函数超过 400 个基本块，图视图暂不绘制（S6 的后续：分块/延迟布局）",
                "This function has more than 400 basic blocks, so the graph is not drawn yet (S6 follow-up: windowed / lazy layout)",
            ))
            .into_any_element();
    }
    if data.nodes.is_empty() {
        return div()
            .size_full()
            .p_4()
            .text_size(px(12.5))
            .text_color(rgb(crate::theme::muted()))
            .child(pick(
                lang,
                "图形：空（未打开工程，或当前地址不在函数内）",
                "Graph: empty (no project open, or the current address is not inside a function)",
            ))
            .into_any_element();
    }

    let zoom = view.zoom;
    let (pan_x, pan_y) = view.pan;
    // Scaled geometry per block, so edges and cards share one transform.
    let scaled: Vec<(f32, f32, f32, f32)> = data
        .nodes
        .iter()
        .map(|node| {
            (
                node.x * zoom + pan_x,
                node.y * zoom + pan_y,
                NODE_W * zoom,
                node.h * zoom,
            )
        })
        .collect();
    let mid_y = |ix: usize| scaled[ix].1 + scaled[ix].3 / 2.0;

    let mut children: Vec<AnyElement> = Vec::new();
    let header = div()
        .absolute()
        .left(px(8.0))
        .top(px(2.0))
        .text_size(px(11.0))
        .text_color(rgb(crate::theme::muted()))
        .child(match data.function {
            Some(addr) => pick_owned(
                lang,
                format!(
                    "函数 {:X} · {} 块 · {} 条边 · {}%",
                    addr.0,
                    data.nodes.len(),
                    data.edges.len(),
                    (zoom * 100.0).round() as i32
                ),
                format!(
                    "Function {:X} · {} blocks · {} edges · {}%",
                    addr.0,
                    data.nodes.len(),
                    data.edges.len(),
                    (zoom * 100.0).round() as i32
                ),
            ),
            None => pick_owned(
                lang,
                format!("{} 块", data.nodes.len()),
                format!("{} blocks", data.nodes.len()),
            ),
        });
    children.push(header.into_any_element());

    for edge in &data.edges {
        let (Some(_from), Some(_to)) = (data.nodes.get(edge.from), data.nodes.get(edge.to)) else {
            continue;
        };
        let color = edge_color(edge.kind);
        let (fx, _, fw, _) = scaled[edge.from];
        let (tx, _, _, _) = scaled[edge.to];
        let fy = mid_y(edge.from);
        let ty = mid_y(edge.to);
        if tx > fx + fw / 2.0 {
            let sx = fx + fw;
            let mid = (sx + tx) / 2.0;
            children.push(seg(sx, fy, mid - sx, 2.0, color));
            children.push(seg(mid, fy.min(ty), 2.0, (ty - fy).abs(), color));
            children.push(seg(mid, ty, tx - mid, 2.0, color));
        } else {
            let gutter = (fx.min(tx) - 16.0).max(2.0);
            children.push(seg(gutter, fy, fx - gutter, 2.0, color));
            children.push(seg(gutter, fy.min(ty), 2.0, (ty - fy).abs(), color));
            children.push(seg(tx + fw, ty, (gutter - tx - fw).abs(), 2.0, color));
        }
    }

    for (ix, node) in data.nodes.iter().enumerate() {
        let (x, y, w, h) = scaled[ix];
        let ws = workspace.clone();
        let addr = node.addr;
        let mut card = div()
            .id(("graph-node", node.block))
            .test_support()
            .absolute()
            .left(px(x))
            .top(px(y))
            .w(px(w))
            .h(px(h))
            .flex()
            .flex_col()
            .overflow_hidden()
            .bg(rgb(crate::theme::surface_2()))
            .border_1()
            .border_color(rgb(crate::theme::border()))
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
                    .bg(rgb(crate::theme::surface_1()))
                    .text_color(rgb(crate::theme::accent()))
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
                    .text_color(rgb(crate::theme::text()))
                    .child(line.clone()),
            );
        }
        children.push(card.into_any_element());
    }

    let wheel_ws = workspace.clone();
    div()
        .size_full()
        .relative()
        .overflow_hidden()
        .on_scroll(
            move |event: &gpui_kit::ScrollEvent, _window, cx: &mut gpui_kit::App| {
                let dy = match event.delta {
                    gpui_kit::ScrollDelta::Lines(lines) => lines.y * 40.0,
                    gpui_kit::ScrollDelta::Pixels(pixels) => pixels.y.as_f32(),
                };
                let dx = match event.delta {
                    gpui_kit::ScrollDelta::Lines(lines) => lines.x * 40.0,
                    gpui_kit::ScrollDelta::Pixels(pixels) => pixels.x.as_f32(),
                };
                let zooming = event.modifiers.control || event.modifiers.platform;
                wheel_ws.update(cx, |workspace, cx| {
                    if zooming {
                        workspace.graph_view.zoom =
                            (workspace.graph_view.zoom * (1.0 + dy * 0.001)).clamp(0.3, 3.0);
                    } else {
                        workspace.graph_view.pan.0 += dx;
                        workspace.graph_view.pan.1 += dy;
                    }
                    cx.notify();
                });
            },
        )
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
        let data = layout(&cfg, Lang::Zh);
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
