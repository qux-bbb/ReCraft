// SPDX-License-Identifier: AGPL-3.0-only
// Copyright (c) 2026 ReCraft contributors

//! Basic-block / control-flow graph construction (M1).
//!
//! Linear decode inside a known function range, split at branch targets and after
//! branch terminators, then connect blocks with typed edges. Jump tables (absolute
//! pointer tables and MSVC's 32-bit image-relative tables) are expanded into edges.

use std::collections::{BTreeMap, BTreeSet};

use recraft_common::{Address, Result};
#[cfg(test)]
use recraft_core::Session;
use recraft_core::SessionView;
use recraft_decode::{DecodedInsn, DecodedOperand, FlowKind};
use recraft_ir::{Reg, RegView, from_name};

const MAX_FUNCTION_INSTRUCTIONS: usize = 20_000;
const MAX_TABLE_ENTRIES: usize = 256;

/// One instruction inside a basic block, with rendered text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfgInsn {
    pub addr: Address,
    pub text: String,
}

/// A basic block: contiguous instructions, half-open `[start, end)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicBlock {
    pub index: usize,
    pub start: Address,
    pub end: Address,
    pub insns: Vec<CfgInsn>,
    /// Outgoing edges as (target block index, kind).
    pub edges: Vec<(usize, EdgeKind)>,
}

/// Why control flows from one block to another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeKind {
    Fallthrough,
    Taken,
    NotTaken,
    Unconditional,
    JumpTable,
}

/// One recognised jump table: targets in table order plus the selector register when it
/// could be traced back to a simple register move.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JumpTable {
    pub targets: Vec<Address>,
    /// Register used as the table index after tracing back (`mov eax, ecx` -> ecx).
    pub selector: Option<RegView>,
}

/// Control-flow graph for one function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cfg {
    pub function: Address,
    pub entry: usize,
    pub blocks: Vec<BasicBlock>,
    /// Branches leaving the function range (tail calls, external jumps).
    pub external: Vec<(Address, Address)>,
    /// Jump tables: dispatch instruction address -> table.
    pub jump_tables: BTreeMap<Address, JumpTable>,
}

#[cfg(any())]
struct RawInsn {
    addr: Address,
    next: Address,
    flow: FlowKind,
    target: Option<Address>,
    insn: Insn,
}

/// Build the CFG for `[start, end)`.
pub fn build_cfg(session: &dyn SessionView, start: Address, end: Address) -> Result<Cfg> {
    let cfg = build_cfg_neutral(session, start, end)?;
    #[cfg(any())]
    {
        if session.arch() == recraft_core::Arch::Aarch64 {
            return build_cfg_neutral(session, start, end, true);
        }
        if matches!(
            session.arch(),
            recraft_core::Arch::X86 | recraft_core::Arch::X64
        ) && x86_kuna_enabled()
        {
            // First Kuna step: reuse the neutral block/edge builder. x86 jump-table
            // recovery is still only in the iced builder and will be ported after this
            // vertical slice.
            return build_cfg_neutral(session, start, end, false);
        }
        let mut raw: Vec<RawInsn> = Vec::new();
        let mut addr = start;
        while addr < end && raw.len() < MAX_FUNCTION_INSTRUCTIONS {
            let Some(insn) = session.insn_at(addr)? else {
                break;
            };
            let next = insn.next_addr();
            if next <= addr {
                break;
            }
            raw.push(RawInsn {
                addr,
                next,
                flow: insn.flow(),
                target: insn.branch_target(),
                insn,
            });
            addr = next;
        }
        if raw.is_empty() {
            return Ok(Cfg {
                function: start,
                entry: 0,
                blocks: Vec::new(),
                external: Vec::new(),
                jump_tables: BTreeMap::new(),
            });
        }

        // Jump tables: recognize indirect jumps fed by an indexed table load.
        let image_base = session.image().image_base.get();
        let mut tables: BTreeMap<u64, JumpTable> = BTreeMap::new();
        for index in 0..raw.len() {
            if raw[index].flow != FlowKind::IndirectBranch {
                continue;
            }
            if let Some(table) = detect_jump_table(session, &raw, index, start, end, image_base) {
                tables.insert(raw[index].addr.get(), table);
            }
        }

        // Leaders: function entry, branch targets inside the range, the instruction after
        // a branch, and every jump-table target.
        let mut leaders: BTreeSet<u64> = BTreeSet::new();
        leaders.insert(start.get());
        for insn in &raw {
            if matches!(
                insn.flow,
                FlowKind::ConditionalBranch | FlowKind::UnconditionalBranch
            ) {
                if let Some(target) = insn.target
                    && target >= start
                    && target < end
                {
                    leaders.insert(target.get());
                }
                if insn.next >= start && insn.next < end {
                    leaders.insert(insn.next.get());
                }
            }
        }
        for table in tables.values() {
            for target in &table.targets {
                if *target >= start && *target < end {
                    leaders.insert(target.get());
                }
            }
        }

        // Split into blocks.
        let mut blocks: Vec<BasicBlock> = Vec::new();
        let mut current: Vec<usize> = Vec::new();
        let flush = |current: &mut Vec<usize>, blocks: &mut Vec<BasicBlock>, raw: &[RawInsn]| {
            if current.is_empty() {
                return;
            }
            let first = current[0];
            let last = *current.last().unwrap();
            blocks.push(BasicBlock {
                index: blocks.len(),
                start: raw[first].addr,
                end: raw[last].next,
                insns: Vec::new(),
                edges: Vec::new(),
            });
            current.clear();
        };

        for index in 0..raw.len() {
            let insn = &raw[index];
            if !current.is_empty() && leaders.contains(&insn.addr.get()) {
                flush(&mut current, &mut blocks, &raw);
            }
            current.push(index);
            let terminates = matches!(
                insn.flow,
                FlowKind::ConditionalBranch
                    | FlowKind::UnconditionalBranch
                    | FlowKind::IndirectBranch
                    | FlowKind::Return
                    | FlowKind::Interrupt
                    | FlowKind::Trap
                    | FlowKind::Invalid
            );
            let next_is_leader =
                index + 1 < raw.len() && leaders.contains(&raw[index + 1].addr.get());
            if terminates || next_is_leader {
                flush(&mut current, &mut blocks, &raw);
            }
        }
        flush(&mut current, &mut blocks, &raw);

        let mut by_start: BTreeMap<u64, usize> = BTreeMap::new();
        for block in &blocks {
            by_start.insert(block.start.get(), block.index);
        }
        let decoded_insns: Vec<DecodedInsn> = raw.iter().map(|insn| insn.insn.clone()).collect();
        let instruction_index: BTreeMap<u64, usize> = raw
            .iter()
            .enumerate()
            .map(|(index, insn)| (insn.addr.get(), index))
            .collect();

        // Fill instruction text and edges.
        let instruction_index: BTreeMap<u64, usize> = raw
            .iter()
            .enumerate()
            .map(|(index, insn)| (insn.addr.get(), index))
            .collect();
        let decoded: Vec<Insn> = raw.iter().map(|insn| insn.insn).collect();
        let mut external: Vec<(Address, Address)> = Vec::new();

        let mut new_blocks: Vec<BasicBlock> = Vec::with_capacity(blocks.len());
        let mut formatter = session
            .listing_formatter()
            .unwrap_or_else(|_| Formatter::new());
        for block in &blocks {
            let (block_start, block_end) = (block.start, block.end);
            let first = *instruction_index.get(&block_start.get()).unwrap_or(&0);
            let mut cursor = first;
            let mut count = 0usize;
            while cursor < raw.len() && raw[cursor].addr < block_end {
                cursor += 1;
                count += 1;
            }
            // Format from the instructions decoded above instead of asking the session for a
            // second linear disassembly: the text is the same, but rendering a function no
            // longer costs three project queries per instruction.
            let mut insns: Vec<CfgInsn> = Vec::with_capacity(count);
            for raw_insn in raw.iter().skip(first).take(count) {
                let insn = &raw_insn.insn;
                // The listing formatter resolves names, so the graph prints the same text.
                let (mnemonic, operands) = {
                    let (mnemonic, operands) = formatter.format_parts(insn);
                    (mnemonic.to_owned(), operands.to_owned())
                };
                insns.push(CfgInsn {
                    addr: raw_insn.addr,
                    text: format!("{mnemonic} {operands}").trim_end().to_owned(),
                });
            }

            let last = raw
                .iter()
                .rev()
                .find(|insn| insn.addr >= block_start && insn.addr < block_end);
            let mut edges: Vec<(usize, EdgeKind)> = Vec::new();
            if let Some(last) = last {
                match last.flow {
                    FlowKind::ConditionalBranch => {
                        if let Some(target) = last.target {
                            if let Some(&index) = by_start.get(&target.get()) {
                                edges.push((index, EdgeKind::Taken));
                            } else {
                                external.push((last.addr, target));
                            }
                        }
                        if let Some(&index) = by_start.get(&last.next.get()) {
                            edges.push((index, EdgeKind::NotTaken));
                        }
                    }
                    FlowKind::UnconditionalBranch => {
                        if let Some(target) = last.target {
                            if let Some(&index) = by_start.get(&target.get()) {
                                edges.push((index, EdgeKind::Unconditional));
                            } else {
                                external.push((last.addr, target));
                            }
                        }
                    }
                    FlowKind::IndirectBranch => {
                        if let Some(table) = tables.get(&last.addr.get()) {
                            for target in &table.targets {
                                if let Some(&index) = by_start.get(&target.get()) {
                                    edges.push((index, EdgeKind::JumpTable));
                                } else {
                                    external.push((last.addr, *target));
                                }
                            }
                        } else if let Some(&index) = instruction_index.get(&last.addr.get())
                            && let Some(target) =
                                stack_jump_target(&decoded, index, start.get(), end.get())
                        {
                            if let Some(&target_index) = by_start.get(&target) {
                                edges.push((target_index, EdgeKind::Unconditional));
                            } else {
                                external.push((last.addr, Address::new(target)));
                            }
                        }
                    }
                    FlowKind::Return | FlowKind::Interrupt | FlowKind::Trap | FlowKind::Invalid => {
                    }
                    _ => {
                        if let Some(&index) = by_start.get(&last.next.get()) {
                            edges.push((index, EdgeKind::Fallthrough));
                        }
                    }
                }
            }
            edges.dedup();
            new_blocks.push(BasicBlock {
                index: block.index,
                start: block_start,
                end: block_end,
                insns,
                edges,
            });
        }
        blocks = new_blocks;

        let entry = blocks
            .iter()
            .position(|block| block.start == start)
            .unwrap_or(0);

        // The builder sweeps the whole `[start, end)` range linearly, so gaps that are not
        // reachable from the entry (alignment padding, jump tables, data between blocks)
        // show up as blocks too. Drop everything unreachable and renumber so the CFG only
        // contains real code (this also keeps metrics/pseudocode from counting `int3`).
        let mut reachable = vec![false; blocks.len()];
        reachable[entry] = true;
        let mut queue = vec![entry];
        while let Some(index) = queue.pop() {
            for (target, _) in &blocks[index].edges {
                if !reachable[*target] {
                    reachable[*target] = true;
                    queue.push(*target);
                }
            }
        }
        let mut remap = vec![usize::MAX; blocks.len()];
        let mut kept: Vec<BasicBlock> = Vec::new();
        for (old, block) in blocks.iter().enumerate() {
            if reachable[old] {
                remap[old] = kept.len();
                kept.push(block.clone());
            }
        }
        for block in &mut kept {
            block.index = remap[block.index];
            let mut edges = Vec::with_capacity(block.edges.len());
            for (target, kind) in &block.edges {
                let target = remap[*target];
                if target != usize::MAX {
                    edges.push((target, *kind));
                }
            }
            block.edges = edges;
        }
        blocks = kept;
        let entry = remap[entry];

        Ok(Cfg {
            function: start,
            entry,
            blocks,
            external,
            jump_tables: tables
                .into_iter()
                .map(|(dispatch, table)| (Address::new(dispatch), table))
                .collect(),
        })
    }
    Ok(cfg)
}

/// One instruction of the backend-neutral (AArch64 / Kuna x64) CFG.
struct NeutralRaw {
    addr: Address,
    next: Address,
    flow: FlowKind,
    target: Option<Address>,
    text: String,
    insn: DecodedInsn,
}

/// Backend-neutral CFG builder shared by AArch64 and the opt-in x64 Kuna backend.
///
/// The x86 builder above is tied to iced: jump-table recovery, stack-return probes and the
/// session's listing formatter all take iced instructions. This builder does the
/// architecture-independent part: linear decode inside the function range, leaders at
/// branch targets and after branch terminators, typed edges, and a reachability prune.
/// A64 enables its jump-table pass; the first x64 Kuna slice has no jump-table recovery
/// yet, so indirect branches end a block without successors there.
fn build_cfg_neutral(session: &dyn SessionView, start: Address, end: Address) -> Result<Cfg> {
    let x86 = matches!(
        session.arch(),
        recraft_core::Arch::X86 | recraft_core::Arch::X64
    );
    let mut formatter = if x86 {
        Some(session.listing_formatter()?)
    } else {
        None
    };
    let mut raw: Vec<NeutralRaw> = Vec::new();
    let mut addr = start;
    while addr < end && raw.len() < MAX_FUNCTION_INSTRUCTIONS {
        let (insn, text) = if let Some(formatter) = formatter.as_mut() {
            let Some(insn) = session.x86_kuna_insn_at(addr)? else {
                break;
            };
            let (mnemonic, operands) = {
                let (mnemonic, operands) = formatter.format_parts(&insn);
                (mnemonic.to_owned(), operands.to_owned())
            };
            let text = format!("{mnemonic} {operands}").trim_end().to_owned();
            (insn.decoded, text)
        } else {
            let Some(insn) = session.decoded_at(addr)? else {
                break;
            };
            let text = if insn.operands.is_empty() {
                insn.mnemonic.clone()
            } else {
                format!("{} {}", insn.mnemonic, insn.operand_text())
            };
            (insn, text)
        };
        if insn.len == 0 {
            break;
        }
        let next = Address::new(addr.get().saturating_add(u64::from(insn.len)));
        if next <= addr {
            break;
        }
        raw.push(NeutralRaw {
            addr,
            next,
            flow: insn.flow,
            target: insn.branch_target,
            text,
            insn,
        });
        addr = next;
    }
    if raw.is_empty() {
        return Ok(Cfg {
            function: start,
            entry: 0,
            blocks: Vec::new(),
            external: Vec::new(),
            jump_tables: BTreeMap::new(),
        });
    }

    // Jump tables: `adrp/add` computes the table base, an indexed 64-bit load fetches the
    // absolute target, and `br xN` dispatches. Only patterns whose table contents are
    // in-function addresses are accepted; everything else stays an exit.
    let mut tables: BTreeMap<u64, JumpTable> = BTreeMap::new();
    if !x86 {
        for index in 0..raw.len() {
            if raw[index].flow != FlowKind::IndirectBranch {
                continue;
            }
            if let Some(table) = detect_jump_table_aarch64(session, &raw, index, start, end) {
                tables.insert(raw[index].addr.get(), table);
            }
        }
    } else {
        let image_base = session.image().image_base.get();
        for index in 0..raw.len() {
            if raw[index].flow != FlowKind::IndirectBranch {
                continue;
            }
            if let Some(table) =
                detect_jump_table_x64_neutral(session, &raw, index, start, end, image_base)
            {
                tables.insert(raw[index].addr.get(), table);
            }
        }
    }

    let mut leaders: BTreeSet<u64> = BTreeSet::new();
    leaders.insert(start.get());
    for insn in &raw {
        if matches!(
            insn.flow,
            FlowKind::ConditionalBranch | FlowKind::UnconditionalBranch
        ) {
            if let Some(target) = insn.target
                && target >= start
                && target < end
            {
                leaders.insert(target.get());
            }
            if insn.next >= start && insn.next < end {
                leaders.insert(insn.next.get());
            }
        }
    }
    for table in tables.values() {
        for target in &table.targets {
            if *target >= start && *target < end {
                leaders.insert(target.get());
            }
        }
    }

    let mut blocks: Vec<BasicBlock> = Vec::new();
    let mut current: Vec<usize> = Vec::new();
    let flush = |current: &mut Vec<usize>, blocks: &mut Vec<BasicBlock>, raw: &[NeutralRaw]| {
        if current.is_empty() {
            return;
        }
        let first = current[0];
        let last = *current.last().unwrap();
        blocks.push(BasicBlock {
            index: blocks.len(),
            start: raw[first].addr,
            end: raw[last].next,
            insns: Vec::new(),
            edges: Vec::new(),
        });
        current.clear();
    };
    for index in 0..raw.len() {
        let insn = &raw[index];
        if !current.is_empty() && leaders.contains(&insn.addr.get()) {
            flush(&mut current, &mut blocks, &raw);
        }
        current.push(index);
        let terminates = matches!(
            insn.flow,
            FlowKind::ConditionalBranch
                | FlowKind::UnconditionalBranch
                | FlowKind::IndirectBranch
                | FlowKind::Return
                | FlowKind::Interrupt
                | FlowKind::Trap
                | FlowKind::Invalid
        );
        let next_is_leader = index + 1 < raw.len() && leaders.contains(&raw[index + 1].addr.get());
        if terminates || next_is_leader {
            flush(&mut current, &mut blocks, &raw);
        }
    }
    flush(&mut current, &mut blocks, &raw);

    let mut by_start: BTreeMap<u64, usize> = BTreeMap::new();
    for block in &blocks {
        by_start.insert(block.start.get(), block.index);
    }
    let decoded_insns: Vec<DecodedInsn> = raw.iter().map(|insn| insn.insn.clone()).collect();
    let instruction_index: BTreeMap<u64, usize> = raw
        .iter()
        .enumerate()
        .map(|(index, insn)| (insn.addr.get(), index))
        .collect();
    let mut external: Vec<(Address, Address)> = Vec::new();
    let mut new_blocks: Vec<BasicBlock> = Vec::with_capacity(blocks.len());
    for block in &blocks {
        let (block_start, block_end) = (block.start, block.end);
        let mut insns = Vec::new();
        for raw_insn in raw
            .iter()
            .skip_while(|insn| insn.addr < block_start)
            .take_while(|insn| insn.addr < block_end)
        {
            insns.push(CfgInsn {
                addr: raw_insn.addr,
                text: raw_insn.text.clone(),
            });
        }
        let last = raw
            .iter()
            .rev()
            .find(|insn| insn.addr >= block_start && insn.addr < block_end);
        let mut edges: Vec<(usize, EdgeKind)> = Vec::new();
        if let Some(last) = last {
            match last.flow {
                FlowKind::ConditionalBranch => {
                    if let Some(target) = last.target {
                        if let Some(&index) = by_start.get(&target.get()) {
                            edges.push((index, EdgeKind::Taken));
                        } else {
                            external.push((last.addr, target));
                        }
                    }
                    if let Some(&index) = by_start.get(&last.next.get()) {
                        edges.push((index, EdgeKind::NotTaken));
                    }
                }
                FlowKind::UnconditionalBranch => {
                    if let Some(target) = last.target {
                        if let Some(&index) = by_start.get(&target.get()) {
                            edges.push((index, EdgeKind::Unconditional));
                        } else {
                            external.push((last.addr, target));
                        }
                    }
                }
                FlowKind::IndirectBranch => {
                    if let Some(table) = tables.get(&last.addr.get()) {
                        for target in &table.targets {
                            if let Some(&index) = by_start.get(&target.get()) {
                                edges.push((index, EdgeKind::JumpTable));
                            } else {
                                external.push((last.addr, *target));
                            }
                        }
                    } else if let Some(&raw_index) = instruction_index.get(&last.addr.get())
                        && let Some(target) = stack_jump_target_neutral(
                            &decoded_insns,
                            raw_index,
                            start.get(),
                            end.get(),
                        )
                    {
                        if let Some(&target_index) = by_start.get(&target) {
                            edges.push((target_index, EdgeKind::Unconditional));
                        } else {
                            external.push((last.addr, Address::new(target)));
                        }
                    }
                }
                FlowKind::Return | FlowKind::Interrupt | FlowKind::Trap | FlowKind::Invalid => {}
                _ => {
                    if let Some(&index) = by_start.get(&last.next.get()) {
                        edges.push((index, EdgeKind::Fallthrough));
                    }
                }
            }
        }
        edges.dedup();
        new_blocks.push(BasicBlock {
            index: block.index,
            start: block_start,
            end: block_end,
            insns,
            edges,
        });
    }
    blocks = new_blocks;

    // Drop blocks not reachable from the entry (literal pools, alignment padding, data
    // between functions) and renumber edges the same way the x86 builder does.
    let entry = blocks
        .iter()
        .position(|block| block.start == start)
        .unwrap_or(0);
    let mut reachable = vec![false; blocks.len()];
    reachable[entry] = true;
    let mut queue = vec![entry];
    while let Some(index) = queue.pop() {
        for (target, _) in &blocks[index].edges {
            if !reachable[*target] {
                reachable[*target] = true;
                queue.push(*target);
            }
        }
    }
    let mut remap = vec![usize::MAX; blocks.len()];
    let mut kept: Vec<BasicBlock> = Vec::new();
    for (old, block) in blocks.iter().enumerate() {
        if reachable[old] {
            remap[old] = kept.len();
            kept.push(block.clone());
        }
    }
    for block in &mut kept {
        block.index = remap[block.index];
        let mut edges = Vec::with_capacity(block.edges.len());
        for (target, kind) in &block.edges {
            let target = remap[*target];
            if target != usize::MAX {
                edges.push((target, *kind));
            }
        }
        block.edges = edges;
    }
    let entry = remap[entry];
    Ok(Cfg {
        function: start,
        entry,
        blocks: kept,
        external,
        jump_tables: tables
            .into_iter()
            .map(|(dispatch, table)| (Address::new(dispatch), table))
            .collect(),
    })
}

fn a64_register_view(name: &str) -> Option<RegView> {
    let (rest, width) = if let Some(rest) = name.strip_prefix('x') {
        (rest, 8)
    } else {
        (name.strip_prefix('w')?, 4)
    };
    let number: u16 = rest.parse().ok()?;
    (number <= 30).then(|| Reg::aarch64(number, width, false))
}

/// Resolve a register that holds a constant address from a short, straight-line A64
/// `adrp`/`add` (or `mov` alias) chain before `before`. Crossing another control-flow
/// instruction or finding a different instruction that writes the register gives up.
fn a64_constant_before(raw: &[NeutralRaw], before: usize, register: &str) -> Option<u64> {
    let lower = before.saturating_sub(16);
    let mut index = before;
    while index > lower {
        index -= 1;
        if raw[index].flow != FlowKind::Next {
            return None;
        }
        let insn = &raw[index].insn;
        if !insn.writes.iter().any(|written| written == register) {
            continue;
        }
        return match insn.mnemonic.as_str() {
            "adrp" => match insn.operands.get(1)? {
                DecodedOperand::Immediate(value) => Some((*value as u64) & !0xfff),
                _ => None,
            },
            "add" => {
                let DecodedOperand::Register { name: source, .. } = insn.operands.get(1)? else {
                    return None;
                };
                let DecodedOperand::Immediate(offset) = insn.operands.get(2)? else {
                    return None;
                };
                if let Some(DecodedOperand::Shift { amount, .. }) = insn.operands.get(3)
                    && *amount != 0
                {
                    return None;
                }
                let base = a64_constant_before(raw, index, source)?;
                Some(base.wrapping_add(*offset as u64))
            }
            "mov" => {
                let DecodedOperand::Register { name: source, .. } = insn.operands.get(1)? else {
                    return None;
                };
                a64_constant_before(raw, index, source)
            }
            "movz" => {
                let DecodedOperand::Immediate(value) = insn.operands.get(1)? else {
                    return None;
                };
                let shift = match insn.operands.get(2) {
                    Some(DecodedOperand::Immediate(shift)) => *shift as u32,
                    Some(DecodedOperand::Shift { amount, .. }) => u32::from(*amount),
                    _ => 0,
                };
                (*value as u64).checked_shl(shift)
            }
            _ => None,
        };
    }
    None
}

/// AArch64 jump table: `adrp`/`add` base, `ldr xN, [base, index, lsl #3]` of absolute
/// 64-bit targets, then `br xN`. The selector is the index register of the load.
fn detect_jump_table_aarch64(
    session: &dyn SessionView,
    raw: &[NeutralRaw],
    jmp_index: usize,
    start: Address,
    end: Address,
) -> Option<JumpTable> {
    let jump = &raw[jmp_index].insn;
    if jump.mnemonic != "br" {
        return None;
    }
    let DecodedOperand::Register {
        name: target_register,
        ..
    } = jump.operands.first()?
    else {
        return None;
    };
    let lookback = jmp_index.saturating_sub(12);
    let mut load_index = None;
    for index in (lookback..jmp_index).rev() {
        if raw[index].flow != FlowKind::Next {
            break;
        }
        let insn = &raw[index].insn;
        if !insn.writes.iter().any(|written| written == target_register) {
            continue;
        }
        if insn.mnemonic == "ldr" {
            load_index = Some(index);
        }
        break;
    }
    let load_index = load_index?;
    let load = &raw[load_index].insn;
    let DecodedOperand::Memory {
        base: Some(base),
        index: Some(index_register),
        scale: 8,
        disp,
        ..
    } = load.operands.get(1)?
    else {
        return None;
    };
    let base_address = a64_constant_before(raw, load_index, base)?;
    let table = base_address.wrapping_add(*disp as u64);
    let targets = read_table(session, Address::new(table), 8, 0, start, end)?;
    Some(JumpTable {
        targets,
        selector: a64_register_view(index_register),
    })
}

fn neutral_memory_operand(insn: &DecodedInsn) -> Option<&DecodedOperand> {
    insn.operands
        .iter()
        .find(|operand| matches!(operand, DecodedOperand::Memory { .. }))
}

fn neutral_register_name(insn: &DecodedInsn, index: usize) -> Option<&str> {
    match insn.operands.get(index)? {
        DecodedOperand::Register { name, .. } => Some(name),
        _ => None,
    }
}

fn trace_selector_neutral(raw: &[NeutralRaw], at: usize, index_name: &str) -> Option<RegView> {
    let current = from_name(index_name)?;
    for earlier in (at.saturating_sub(12)..at).rev() {
        let insn = &raw[earlier].insn;
        let Some(destination) = neutral_register_name(insn, 0) else {
            continue;
        };
        if from_name(destination).map(|view| view.base) != Some(current.base) {
            continue;
        }
        let source_view = from_name(neutral_register_name(insn, 1)?)?;
        if source_view.base != current.base {
            return Some(source_view);
        }
    }
    Some(current)
}

/// x86-64 jump-table recovery on neutral/Kuna instructions.
///
/// Pattern A is the direct `jmp [index*scale + table]` absolute table. Pattern B is
/// MSVC's image-relative 32-bit table: `lea base, [image_base]; mov dst32, [base +
/// index*4 + disp]; add dst, base; jmp dst`. This mirrors `detect_jump_table` above,
/// but reads Kuna's neutral operands.
fn detect_jump_table_x64_neutral(
    session: &dyn SessionView,
    raw: &[NeutralRaw],
    jmp_index: usize,
    start: Address,
    end: Address,
    image_base: u64,
) -> Option<JumpTable> {
    let jump = &raw[jmp_index].insn;
    if let Some(DecodedOperand::Memory {
        base,
        index: Some(index_name),
        disp,
        ..
    }) = neutral_memory_operand(jump)
        && base.as_deref().is_none_or(|base| base == "rip")
        && *disp != 0
    {
        let entry_size = if session.mode().is_64() { 8 } else { 4 };
        if let Some(targets) = read_table(
            session,
            Address::new(*disp as u64),
            entry_size,
            0,
            start,
            end,
        ) {
            return Some(JumpTable {
                targets,
                selector: trace_selector_neutral(raw, jmp_index, index_name),
            });
        }
    }

    for index in (jmp_index.saturating_sub(10)..jmp_index).rev() {
        let candidate = &raw[index].insn;
        let Some(DecodedOperand::Memory {
            base: Some(base),
            index: Some(index_name),
            scale,
            disp,
            ..
        }) = neutral_memory_operand(candidate)
        else {
            continue;
        };
        if base == "rip" || (*scale != 4 && *scale != 8) {
            continue;
        }
        for earlier in (jmp_index.saturating_sub(14)..index).rev() {
            let lea = &raw[earlier].insn;
            if lea.mnemonic != "lea" || neutral_register_name(lea, 0) != Some(base.as_str()) {
                continue;
            }
            let Some(DecodedOperand::Memory {
                base: lea_base,
                index: None,
                disp: lea_disp,
                ..
            }) = neutral_memory_operand(lea)
            else {
                continue;
            };
            if !matches!(lea_base.as_deref(), None | Some("rip")) {
                continue;
            }
            if *lea_disp as u64 != image_base {
                continue;
            }
            let table = image_base.wrapping_add(*disp as u64);
            let (entry_size, relative_base) = if *scale == 4 {
                (4usize, image_base)
            } else {
                (8usize, 0u64)
            };
            if let Some(targets) = read_table(
                session,
                Address::new(table),
                entry_size,
                relative_base,
                start,
                end,
            ) {
                return Some(JumpTable {
                    targets,
                    selector: trace_selector_neutral(raw, index, index_name),
                });
            }
        }
    }
    None
}

/// Resolve the return-through-stack pattern used by Delphi exception epilogues:
/// `push continuation; ...; pop reg; jmp reg`.
///
/// The value is pushed before the epilogue's optional cleanup test (and before a call to a
/// stdcall API that balances its own argument), so at the final `pop` it is the return
/// address selected by the exception frame. Without this edge the whole `try` body after
/// the epilogue is unreachable and disappears from decompilation.
#[cfg(any())]
pub(crate) fn stack_jump_target(
    insns: &[Insn],
    jmp_index: usize,
    start: u64,
    end: u64,
) -> Option<u64> {
    use recraft_decode::iced_x86::{Mnemonic, OpKind};

    let jmp = insns.get(jmp_index)?;
    if jmp.flow() != FlowKind::IndirectBranch
        || jmp.op_count() == 0
        || jmp.op_kind(0) != OpKind::Register
    {
        return None;
    }
    let register = jmp.op_register(0);
    let pop_index = jmp_index.checked_sub(1)?;
    let pop = &insns[pop_index];
    if pop.mnemonic() != Mnemonic::Pop
        || pop.op_count() == 0
        || pop.op_register(0) != register
        || pop.next_addr() != jmp.addr()
    {
        return None;
    }

    // Only a short epilogue window is meaningful. A `ret`/unconditional `jmp` in the
    // window means the linear instructions are not one fall-through path; stop there.
    let mut argument_pushes = 0usize;
    for candidate in insns[..pop_index].iter().rev().take(24) {
        if matches!(
            candidate.flow(),
            FlowKind::Return | FlowKind::UnconditionalBranch
        ) {
            break;
        }
        if candidate.mnemonic() != Mnemonic::Push {
            continue;
        }
        argument_pushes += 1;
        if argument_pushes > 4 {
            break;
        }
        let target = match candidate.op_kind(0) {
            OpKind::Immediate8to32 => u64::from(candidate.immediate8to32() as u32),
            OpKind::Immediate32 => u64::from(candidate.immediate32()),
            OpKind::Immediate32to64 => candidate.immediate32to64() as u64,
            OpKind::Immediate64 => candidate.immediate64(),
            _ => continue,
        };
        if target >= start && target < end {
            return Some(target);
        }
    }
    None
}

/// Neutral sibling of [`stack_jump_target`] for the Kuna-backed scan path.
pub(crate) fn stack_jump_target_neutral(
    insns: &[DecodedInsn],
    jmp_index: usize,
    start: u64,
    end: u64,
) -> Option<u64> {
    let jmp = insns.get(jmp_index)?;
    if jmp.flow != FlowKind::IndirectBranch {
        return None;
    }
    let DecodedOperand::Register {
        name: jump_register,
        ..
    } = jmp.operands.first()?
    else {
        return None;
    };
    let pop_index = jmp_index.checked_sub(1)?;
    let pop = &insns[pop_index];
    if pop.mnemonic != "pop" {
        return None;
    }
    let DecodedOperand::Register {
        name: pop_register, ..
    } = pop.operands.first()?
    else {
        return None;
    };
    if pop_register != jump_register {
        return None;
    }
    if Address::new(pop.addr.get().saturating_add(u64::from(pop.len))) != jmp.addr {
        return None;
    }

    let mut argument_pushes = 0usize;
    for candidate in insns[..pop_index].iter().rev().take(24) {
        if matches!(
            candidate.flow,
            FlowKind::Return | FlowKind::UnconditionalBranch
        ) {
            break;
        }
        if candidate.mnemonic != "push" {
            continue;
        }
        argument_pushes += 1;
        if argument_pushes > 4 {
            break;
        }
        let Some(DecodedOperand::Immediate(target)) = candidate.operands.first() else {
            continue;
        };
        let target = *target as u64;
        if target >= start && target < end {
            return Some(target);
        }
    }
    None
}

/// Trace the table-index register back through simple `mov dst, src` moves so the
/// emitted `switch` can name the original selector (often an argument).
#[cfg(any())]
fn trace_selector(raw: &[RawInsn], at: usize, index: Register) -> Option<RegView> {
    fn from_iced(register: Register) -> Option<RegView> {
        from_name(&format!("{register:?}").to_ascii_lowercase())
    }
    let current = from_iced(index)?;
    for earlier in (at.saturating_sub(12)..at).rev() {
        let insn = raw[earlier].insn;
        let destination = insn.op_register(0);
        if from_iced(destination).map(|view| view.base) != Some(current.base) {
            continue;
        }
        let source = insn.op_register(1);
        let source_view = from_iced(source)?;
        if source_view.base != current.base {
            return Some(source_view);
        }
    }
    Some(current)
}

#[cfg(any())]
fn detect_jump_table(
    session: &dyn SessionView,
    raw: &[RawInsn],
    jmp_index: usize,
    start: Address,
    end: Address,
    image_base: u64,
) -> Option<JumpTable> {
    let jmp = raw[jmp_index].insn;

    // Pattern A: `jmp qword ptr [index*scale + table]` with absolute pointers.
    if let Some((table, _scale)) = jmp.memory_indexed_table()
        && table != 0
    {
        let entry_size = if session.mode().is_64() { 8 } else { 4 };
        if let Some(targets) = read_table(session, Address::new(table), entry_size, 0, start, end) {
            return Some(JumpTable {
                targets,
                selector: trace_selector(raw, jmp_index, jmp.memory_index()),
            });
        }
    }

    // Pattern B: MSVC x64 image-relative table.
    //   lea base, [image_base]
    //   mov dst32, [base + index*4 + disp]
    //   add dst, base
    //   jmp dst
    let lookback_start = jmp_index.saturating_sub(10);
    for index in (lookback_start..jmp_index).rev() {
        let candidate = raw[index].insn;
        if !candidate.has_memory_operand() {
            continue;
        }
        let base = candidate.memory_base();
        if base == Register::None || base == Register::RIP {
            continue;
        }
        if candidate.memory_index() == Register::None {
            continue;
        }
        let scale = candidate.memory_index_scale();
        if scale != 4 && scale != 8 {
            continue;
        }
        for earlier in (jmp_index.saturating_sub(14)..index).rev() {
            let lea = raw[earlier].insn;
            if !lea.memory_is_direct() || lea.op_register(0) != base {
                continue;
            }
            let base_value = lea.memory_displacement64();
            if base_value != image_base {
                continue;
            }
            let table = base_value.wrapping_add(candidate.memory_displacement64());
            let (entry_size, relative_base) = if scale == 4 {
                (4usize, base_value)
            } else {
                (8usize, 0u64)
            };
            if let Some(targets) = read_table(
                session,
                Address::new(table),
                entry_size,
                relative_base,
                start,
                end,
            ) {
                return Some(JumpTable {
                    targets,
                    selector: trace_selector(raw, index, candidate.memory_index()),
                });
            }
        }
    }
    None
}

/// Read consecutive table entries that stay inside `[start, end)`; at least two valid
/// entries are required so a stray indirect jump is not mistaken for a table.
fn read_table(
    session: &dyn SessionView,
    table: Address,
    entry_size: usize,
    relative_base: u64,
    start: Address,
    end: Address,
) -> Option<Vec<Address>> {
    let mut targets = Vec::new();
    for index in 0..MAX_TABLE_ENTRIES {
        let addr = Address::new(table.get() + (index * entry_size) as u64);
        let mut buffer = [0u8; 8];
        let read = session.read_at(addr, &mut buffer[..entry_size]).ok()?;
        if read < entry_size {
            break;
        }
        let raw_value = u64::from_le_bytes(buffer);
        let target = if relative_base != 0 {
            let value = if entry_size == 4 {
                i64::from(raw_value as u32 as i32)
            } else {
                raw_value as i64
            };
            relative_base.wrapping_add_signed(value)
        } else {
            raw_value
        };
        let target = Address::new(target);
        if target < start || target >= end {
            break;
        }
        targets.push(target);
    }
    (targets.len() >= 2).then_some(targets)
}

/// Assign each block a layer using breadth-first distance from the entry.
pub fn layers(cfg: &Cfg) -> Vec<usize> {
    let mut layer = vec![usize::MAX; cfg.blocks.len()];
    if cfg.blocks.is_empty() {
        return layer;
    }
    layer[cfg.entry] = 0;
    let mut queue = std::collections::VecDeque::from([cfg.entry]);
    while let Some(index) = queue.pop_front() {
        let next_layer = layer[index] + 1;
        for &(target, _) in &cfg.blocks[index].edges {
            if target < layer.len() && layer[target] == usize::MAX {
                layer[target] = next_layer;
                queue.push_back(target);
            }
        }
    }
    // Unreachable blocks go to a final row rather than off-canvas.
    let max_layer = layer
        .iter()
        .filter(|&&value| value != usize::MAX)
        .max()
        .copied()
        .unwrap_or(0);
    for value in &mut layer {
        if *value == usize::MAX {
            *value = max_layer + 1;
        }
    }
    layer
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn corpus_path() -> Option<PathBuf> {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/build/x64/corpus.exe");
        path.exists().then_some(path)
    }

    fn open(bytes: &[u8]) -> (Session, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("cfg.rcraft");
        let session = Session::create(&project, bytes, &mut |_, _| {}, &|| false).unwrap();
        (session, dir)
    }

    fn function_bounds(session: &mut Session, name: &str) -> (Address, Address) {
        let analysis = crate::analyze(session).unwrap();
        let image = session.image().clone();
        let export = image
            .exports
            .iter()
            .find(|export| export.name.as_deref() == Some(name))
            .unwrap_or_else(|| panic!("export {name} missing"));
        let start = Address::new(image.image_base.get() + u64::from(export.rva));
        let function = analysis
            .functions
            .iter()
            .find(|function| function.start == start)
            .unwrap_or_else(|| panic!("function {name} not discovered"));
        (function.start, function.end)
    }

    /// `build_cfg` formats block text from the instructions it already decoded. That must
    /// stay byte-identical to what the linear-disassembly view prints for the same block.
    #[test]
    fn block_text_matches_the_disassembly_view() {
        let Some(path) = corpus_path() else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (mut session, _dir) = open(&bytes);
        let (start, end) = function_bounds(&mut session, "branchy");
        let cfg = build_cfg(&session, start, end).unwrap();
        assert!(!cfg.blocks.is_empty());
        for block in &cfg.blocks {
            let lines = session.disasm(block.start, block.insns.len()).unwrap();
            assert_eq!(lines.len(), block.insns.len());
            for (insn, line) in block.insns.iter().zip(&lines) {
                assert_eq!(insn.addr, line.addr);
                let expected = format!("{} {}", line.mnemonic, line.operands)
                    .trim_end()
                    .to_owned();
                assert_eq!(insn.text, expected);
            }
        }
    }

    #[test]
    fn branchy_has_three_blocks() {
        let Some(path) = corpus_path() else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (mut session, _dir) = open(&bytes);
        let (start, end) = function_bounds(&mut session, "branchy");
        let cfg = build_cfg(&session, start, end).unwrap();
        assert!(
            cfg.blocks.len() >= 3,
            "expected >= 3 blocks, got {}",
            cfg.blocks.len()
        );
        for block in &cfg.blocks {
            for &(target, _) in &block.edges {
                assert!(target < cfg.blocks.len(), "edge target out of range");
            }
        }
        assert_eq!(cfg.entry, 0);
    }

    #[test]
    fn loopy_has_a_back_edge() {
        let Some(path) = corpus_path() else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (mut session, _dir) = open(&bytes);
        let (start, end) = function_bounds(&mut session, "loopy");
        let cfg = build_cfg(&session, start, end).unwrap();
        assert!(cfg.blocks.len() >= 3);
        let has_back_edge = cfg
            .blocks
            .iter()
            .any(|block| block.edges.iter().any(|&(target, _)| target <= block.index));
        assert!(has_back_edge, "loop should produce a back edge");
        let layer = layers(&cfg);
        assert!(layer.iter().any(|&value| value > 0));
    }

    #[test]
    fn switcher_big_expands_jump_table() {
        let Some(path) = corpus_path() else {
            return;
        };
        let bytes = std::fs::read(path).unwrap();
        let (mut session, _dir) = open(&bytes);
        let (start, end) = function_bounds(&mut session, "switcher_big");
        let cfg = build_cfg(&session, start, end).unwrap();
        let table_edges: usize = cfg
            .blocks
            .iter()
            .map(|block| {
                block
                    .edges
                    .iter()
                    .filter(|(_, kind)| *kind == EdgeKind::JumpTable)
                    .count()
            })
            .sum();
        assert!(
            table_edges >= 5,
            "expected jump-table edges, got {table_edges} (blocks: {})",
            cfg.blocks.len()
        );
    }

    #[test]
    fn notepad_entry_cfg_is_connected() {
        let Ok(bytes) = std::fs::read("C:/Windows/System32/notepad.exe") else {
            return;
        };
        let (mut session, _dir) = open(&bytes);
        let analysis = crate::analyze(&mut session).unwrap();
        let function = analysis
            .functions
            .iter()
            .find(|function| function.start == session.entry_point())
            .expect("entry function missing");
        let cfg = build_cfg(&session, function.start, function.end).unwrap();
        assert!(!cfg.blocks.is_empty());
        for block in &cfg.blocks {
            assert!(
                !block.insns.is_empty(),
                "block {} at {:#x} has no instructions",
                block.index,
                block.start.get()
            );
        }
    }

    #[test]
    fn aarch64_cfg_uses_the_neutral_decoder() {
        let path =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/aarch64/tiny.elf");
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        let (mut session, _dir) = open(&bytes);
        let analysis = crate::analyze(&mut session).unwrap();
        let function = analysis
            .functions
            .iter()
            .find(|function| function.start == Address::new(0x1024))
            .expect("fixture_03 missing");
        let cfg = build_cfg(&session, function.start, function.end).unwrap();
        assert!(!cfg.blocks.is_empty());
        let entry = &cfg.blocks[cfg.entry];
        assert!(
            entry
                .insns
                .iter()
                .any(|insn| insn.text.starts_with("b.lt ")),
            "{:?}",
            entry.insns
        );
        assert!(entry.edges.iter().any(|(_, kind)| *kind == EdgeKind::Taken));
        assert!(
            entry
                .edges
                .iter()
                .any(|(_, kind)| *kind == EdgeKind::NotTaken)
        );
        for block in &cfg.blocks {
            for &(target, _) in &block.edges {
                assert!(target < cfg.blocks.len(), "edge target out of range");
            }
        }
        assert!(
            cfg.blocks
                .iter()
                .flat_map(|block| &block.insns)
                .any(|insn| { insn.addr == Address::new(0x1024) && insn.text == "cmp x0, #0x4" })
        );
    }

    #[test]
    fn a64_jump_table_constants_resolve_through_adrp_and_add() {
        // adrp x1, #0xe0000 ; add x1, x1, #0xc80 ; ldr x27, [x1, x3, lsl #3] ;
        // br x27 — the sequence Go emits for a switch table.
        let words = [0xf000_0661u32, 0x9132_0021, 0xf863_783b, 0xd61f_0360];
        let mut raw = Vec::new();
        for (index, word) in words.into_iter().enumerate() {
            let addr = Address::new(0x1119c + index as u64 * 4);
            let Some(insn) = recraft_decode::decode_aarch64(&word.to_le_bytes(), addr) else {
                return;
            };
            raw.push(NeutralRaw {
                addr,
                next: Address::new(addr.get() + 4),
                flow: insn.flow,
                target: insn.branch_target,
                text: String::new(),
                insn,
            });
        }
        assert_eq!(
            a64_constant_before(&raw, 2, "x1"),
            Some(0xe0c80),
            "adrp page + add offset resolves the table base"
        );
        let selector = a64_register_view("x3").expect("x3 is a valid selector");
        assert_eq!(selector.name(), "x3");
    }
}
